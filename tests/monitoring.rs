//! What those who watch an app hear: events and errors, on every database.

mod support;

use noolara::cable;
use noolara::cache::{CacheStore, Count};
use noolara::config::{Config, Environment};
use noolara::jobs::Retry;
use noolara::monitoring::{self, ErrorReport, Event, Severity};
use noolara::prelude::*;
use noolara::record::Dialect;
use noolara::storage::{Memory, PurgeJob};
use noolara::support::current;
use noolara::testing::TestClient;
use serde_json::Value as Json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    #[validates(presence)]
    title: String,
    cover: HasOneAttached,
}

impl Model for Post {
    async fn after_rollback(&self, _: &Db) -> Result<()> {
        if self.title == "Trouble" { Err(Error::msg("the rollback has a problem of its own")) } else { Ok(()) }
    }
}

struct CreatePosts;
impl Migration for CreatePosts {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("posts", |t| {
            t.string("title").not_null();
        });
    }
}

#[derive(Serialize, Deserialize)]
struct CountWords {
    text: String,
}

impl Job for CountWords {
    fn queue() -> &'static str {
        "words"
    }
    async fn perform(self, app: App) -> Result<()> {
        monitoring::set_context("words", self.text.split_whitespace().count());
        app.db()?.scalar::<i64>("SELECT 1", &[]).await?;
        match self.text.as_str() {
            "" => Err(Error::msg("there is nothing to count")),
            "panic" => panic!("too many words"),
            _ => Ok(()),
        }
    }
    fn after_failure(_: &Error, attempt: u32) -> Retry {
        if attempt < 2 { Retry::In(0.seconds()) } else { Retry::Never }
    }
}

struct PostsController;
impl Controller for PostsController {
    async fn before_action(c: &mut Context) -> Result<()> {
        monitoring::set_context("visitor", c.params().get_str("visitor").unwrap_or("nobody".into()));
        if c.params().get_str("visitor").is_some_and(|name| name == "burglar") {
            return Err(Error::Halt(Box::new(c.redirect_to("/"))));
        }
        Ok(())
    }
}

impl PostsController {
    async fn index(c: Context) -> Result<Response> {
        let posts = Post::all(c.db()?).await?;
        c.render("posts/index", context! { posts })
    }

    async fn create(c: Context) -> Result<Response> {
        let mut post = Post::new_from(&c.params().require("post")?.permit(&["title", "cover"]))?;
        post.save(c.db()?).await?;
        CountWords { text: post.title.clone() }.perform_later().await?;
        c.app().mailer().deliver(Mail::new().to("ada@example.com").from("blog@example.com").subject(&post.title).text("Look")).await?;
        c.app().cable().broadcast("posts", &post).await?;
        Ok(c.redirect_to("/posts"))
    }

    /// What the database sees of this statement.
    async fn statement(c: Context) -> Result<Response> {
        let db = c.db()?;
        let sql = match db.dialect() {
            Dialect::Postgres => "SELECT current_query()",
            Dialect::MySql => "SELECT info FROM information_schema.processlist WHERE id = CONNECTION_ID()",
            Dialect::Sqlite => "SELECT 'SQLite does not tell'",
        };
        Ok(Response::text(db.scalar::<String>(sql, &[]).await?))
    }

    async fn limited(c: Context) -> Result<Response> {
        c.rate_limit(1, 1.hour()).await?;
        Ok(Response::text("fine"))
    }

    async fn broken(c: Context) -> Result<Response> {
        match c.params().get_str("how").unwrap_or_default().as_str() {
            "handled" => {
                let words = CountWords { text: String::new() }.perform(c.app().clone()).await.or_report();
                assert!(words.is_none());
                Ok(Response::text("It works without words"))
            }
            "reported" => {
                Err::<(), _>(Error::msg("somebody knows already")).reported()?;
                unreachable!()
            }
            "panic" => panic!("ouch"),
            "found" => Err(Error::RecordNotFound("Post".into())),
            "unexpected" => {
                monitoring::unexpected("nobody has thought of this")?;
                Ok(Response::text("It goes on"))
            }
            _ => Err(Error::msg("the disk is full")),
        }
    }
}

#[derive(Default)]
struct RoomChannel;
impl Channel for RoomChannel {
    async fn subscribed(&mut self, sub: &Subscription) -> Result<()> {
        if sub.params().get("room").is_some_and(|room| room == "closed") { Err(Error::Forbidden) } else { Ok(()) }
    }
    async fn perform(&mut self, _: &Subscription, action: &str, _: Params) -> Result<()> {
        if action == "break" { Err(Error::msg("the room is on fire")) } else { Ok(()) }
    }
}

/// A store that doesn't work.
struct Broken;
impl CacheStore for Broken {
    async fn read(&self, _: &[String]) -> Result<Vec<Option<String>>> {
        Err(Error::msg("the cache can't be reached"))
    }
    async fn write(&self, _: Vec<(String, String)>, _: Option<chrono::Duration>) -> Result<()> {
        Err(Error::msg("the cache can't be reached"))
    }
    async fn delete(&self, _: &[String]) -> Result<u64> {
        Ok(0)
    }
    async fn increment(&self, _: &str, _: i64, _: Option<chrono::Duration>) -> Result<Count> {
        Err(Error::msg("the cache can't be reached"))
    }
    async fn clear(&self) -> Result<()> {
        Ok(())
    }
}

struct Site {
    client: TestClient,
    _dir: TempDir,
}

impl std::ops::Deref for Site {
    type Target = TestClient;
    fn deref(&self) -> &TestClient {
        &self.client
    }
}

async fn site(test: &str, change: impl FnOnce(&mut Config), more: impl FnOnce(Application) -> Application) -> Site {
    let db = support::database(&format!("monitoring_{test}")).await;
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| {
        let file = dir.path().join("app/views").join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("layouts/application.html", "<body>{{ yield }}</body>");
    write("posts/_post.html", "<li>{{ post.title }}</li>");
    write("posts/_empty.html", "Nothing");
    write(
        "posts/index.html",
        "{% call cache(\"head\") %}<h1>Posts</h1>{% endcall %}{{ render(posts) }}{% if not posts %}{{ render(\"posts/empty\") }}{% endif %}",
    );
    let mut config = Config::defaults(Environment::Test);
    config.root = dir.path().to_path_buf();
    config.database.url = String::new();
    config.cache.store = "memory".into();
    config.storage.service = "files".into();
    change(&mut config);
    let app = Application::with_config(config)
        .database(db)
        .migrations(vec![Box::new(CreatePosts)])
        .storage_service("files", Memory::default())
        .cache_store("broken", Broken)
        .job::<CountWords>()
        .channel::<RoomChannel>()
        .routes(|r| {
            r.controller::<PostsController>(|r| {
                r.root(PostsController::index);
                r.get("/posts", PostsController::index);
                r.post("/posts", PostsController::create);
                r.get("/limited", PostsController::limited);
                r.get("/broken", PostsController::broken);
            });
        });
    let app = more(app).build().await.unwrap();
    app.migrate().await.unwrap();
    Site { client: TestClient::new(app), _dir: dir }
}

fn names(events: &[Event]) -> Vec<&str> {
    events.iter().map(|event| event.name.as_str()).collect()
}

async fn until(is_true: impl AsyncFn() -> bool) {
    for _ in 0..4000 {
        if is_true().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("waited in vain");
}

/// The only one with this name.
fn one<'a>(events: &'a [Event], name: &str) -> &'a Event {
    let found: Vec<&Event> = events.iter().filter(|event| event.name == name).collect();
    assert_eq!(found.len(), 1, "{name} in {:?}", names(events));
    found[0]
}

#[tokio::test]
async fn requests() {
    let site = site("requests", |_| {}, |app| app).await;
    let (page, events) = site.capture_events("*", site.get("/posts?visitor=ada&password=secret")).await;
    let page = page.assert_ok().assert_contains("<body><h1>Posts</h1>Nothing</body>");
    assert_eq!(
        names(&events),
        [
            "sql.record",
            "read_fragment.view",
            "render_partial.view",
            "render_template.view",
            "render_layout.view",
            "process_action.controller"
        ]
    );
    let done = one(&events, "process_action.controller");
    let about = |key: &str| done.payload[key].clone();
    assert_eq!([about("controller"), about("action"), about("method"), about("path")], ["posts", "index", "GET", "/posts"]);
    assert_eq!((about("status"), about("format"), about("queries")), (json!(200), json!("html"), json!(1)));
    assert_eq!(about("params"), json!({ "visitor": "ada", "password": "[FILTERED]" }), "nobody hears of passwords");
    assert!(done.error.is_none() && about("view_time").as_f64() > Some(0.0) && about("query_time").as_f64() > Some(0.0));
    // It has begun before the others, and has taken longer than they have.
    assert!(events.iter().all(|event| event.duration <= done.duration));

    // All of them belong to the same request, and know what the controller has said about it.
    let id = page.header("x-request-id").unwrap();
    for event in &events {
        let mut expected = json!({ "request_id": id, "method": "GET", "path": "/posts", "controller": "posts", "action": "index" });
        expected["visitor"] = "ada".into();
        assert_eq!(event.context, expected, "{}", event.name);
    }
    let sql = one(&events, "sql.record");
    assert!(sql.payload["sql"].as_str().unwrap().starts_with("SELECT") && sql.payload["sql"].as_str().unwrap().contains("posts"));
    assert_eq!((&sql.payload["database"], &sql.payload["rows"], &sql.payload["replica"]), (&json!("primary"), &json!(0), &json!(false)));
    assert_eq!(one(&events, "render_template.view").payload, json!({ "template": "posts/index.html" }));
    assert_eq!(one(&events, "render_layout.view").payload, json!({ "template": "layouts/application.html" }));
    assert_eq!(one(&events, "render_partial.view").payload, json!({ "template": "posts/_empty.html" }));
    assert_eq!(one(&events, "read_fragment.view").payload["hit"], false);

    // The next one finds the fragment.
    let (_, events) = site.capture_events("read_fragment.view", site.get("/posts")).await;
    assert_eq!(events[0].payload["hit"], true);

    // What isn't a page has an event as well.
    let (_, events) = site.capture_events("controller", site.get("/nowhere")).await;
    let done = one(&events, "process_action.controller");
    assert_eq!((&done.payload["status"], &done.payload["controller"], &done.payload["action"]), (&json!(404), &json!(""), &json!("")));
    assert!(done.error.as_deref().unwrap().contains("/nowhere"));
    assert_eq!(done.context["path"], "/nowhere");

    // Nobody listens any more.
    site.get("/posts").await.assert_ok();
    let (_, events) = site.capture_events("nothing.like_this", site.get("/posts")).await;
    assert!(events.is_empty());
}

#[tokio::test]
async fn what_a_request_does() {
    let site = site("actions", |_| {}, |app| app).await;
    let form = [("post[title]", "Three little words"), ("post[admin]", "1")];
    let (_, events) = site.capture_events("*", site.post_form("/posts", &form)).await;
    assert_eq!(one(&events, "unpermitted_parameters.controller").payload, json!({ "keys": ["admin"] }));
    assert_eq!(one(&events, "redirect_to.controller").payload, json!({ "location": "/posts", "status": 303 }));
    let transaction = one(&events, "transaction.record");
    assert_eq!(transaction.payload, json!({ "database": "primary", "outcome": "commit" }));

    let job = one(&events, "enqueue.jobs");
    let payload = job.payload.as_object().unwrap();
    assert_eq!((&payload["job"], &payload["queue"]), (&json!("CountWords"), &json!("words")));
    assert!(payload.contains_key("run_at") && !job.payload.to_string().contains("little"), "nobody hears of the arguments");

    let mail = one(&events, "deliver.mailer");
    assert_eq!((&mail.payload["subject"], &mail.payload["to"]), (&json!("Three little words"), &json!(["ada@example.com"])));
    assert_eq!(mail.payload["delivery_method"], "test");
    assert!(mail.payload["message_id"].is_string() && mail.payload.get("text_body").is_none());

    let broadcast = one(&events, "broadcast.cable");
    assert_eq!(broadcast.payload["stream"], "posts");
    assert!(broadcast.payload["bytes"].as_u64() > Some(20));
    assert!(events.iter().all(|event| event.context["action"] == "create"));

    // The collection.
    let (_, events) = site.capture_events("view", site.get("/posts")).await;
    assert_eq!(names(&events), ["read_fragment.view", "render_collection.view", "render_template.view", "render_layout.view"]);
    assert_eq!(events[1].payload, json!({ "template": "posts/_post.html", "count": 1 }));

    // Those who aren't let in.
    let (_, events) = site.capture_events("controller", site.get("/posts?visitor=burglar")).await;
    assert_eq!(names(&events), ["halted_callback.controller", "redirect_to.controller", "process_action.controller"]);
    assert_eq!(events[0].payload, json!({ "controller": "posts" }));
    site.get("/limited").await.assert_ok();
    let (_, events) = site.capture_events("rate_limit.controller", site.get("/limited")).await;
    let about = &events[0].payload;
    assert_eq!((&about["limit"], &about["count"], &about["within"]), (&json!(1), &json!(2), &json!(3_600_000)));
    assert!(about["key"].as_str().unwrap().starts_with("posts#limited:"));
}

#[tokio::test]
async fn work_in_the_background() {
    let site = site("jobs", |_| {}, |app| app).await;
    let jobs = site.app().jobs();
    let now = async |text: &str| {
        let (_, events) = site.capture_events("jobs", jobs.perform_now(CountWords { text: text.into() })).await;
        one(&events, "perform.jobs").clone()
    };
    let done = now("one two").await;
    assert_eq!((&done.payload["job"], &done.payload["queue"], &done.payload["id"]), (&json!("CountWords"), &json!("words"), &Json::Null));
    assert_eq!((&done.payload["outcome"], &done.payload["queries"], &done.payload["attempt"]), (&json!("done"), &json!(1), &json!(1)));
    let failed = now("").await;
    assert_eq!((&failed.payload["outcome"], failed.error.as_deref()), (&json!("failed"), Some("there is nothing to count")));

    // Those of the tests, and of the workers of a server.
    jobs.perform_later(CountWords { text: "a b c".into() }).await.unwrap();
    let (done, events) = site.capture_events("*", jobs.perform_enqueued()).await;
    assert_eq!(done.unwrap(), 1);
    assert_eq!(
        one(&events, "perform.jobs").context,
        json!({ "job": "CountWords", "job_id": null, "queue": "words", "attempt": 1, "words": 3 })
    );
    assert_eq!(one(&events, "sql.record").context["words"], 3);
    jobs.set_adapter(noolara::jobs::Adapter::Inline);
    let work = jobs.queue("urgent").perform_later(CountWords { text: "a b".into() });
    let (_, events) = site.capture_events("*", work).await;
    let done = one(&events, "perform.jobs");
    assert_eq!((&done.payload["outcome"], &done.payload["queue"]), (&json!("done"), &json!("urgent")));
    assert_eq!((&done.payload["queries"], &one(&events, "sql.record").context["job"]), (&json!(1), &json!("CountWords")));

    // Whatever a job fails with is only the end when it isn't tried again.
    jobs.set_adapter(noolara::jobs::Adapter::Database);
    let work = async |text: &str| {
        jobs.perform_later(CountWords { text: text.into() }).await.unwrap();
        jobs.start();
        until(async || jobs.stats().await.unwrap().failed == 1).await;
        jobs.stop().await;
    };
    let watched = site.capture_events("perform.jobs", work("panic"));
    let ((_, events), errors) = site.capture_errors(watched).await;
    let outcomes: Vec<_> = events.iter().map(|event| (event.payload["attempt"].clone(), event.payload["outcome"].clone())).collect();
    assert_eq!(outcomes, [(json!(1), json!("retry")), (json!(2), json!("failed"))]);
    assert!(events[1].error.as_deref().unwrap().contains("too many words"));
    assert_eq!(errors.len(), 1);
    assert_eq!((&errors[0]["source"], &errors[0]["handled"], &errors[0]["severity"]), (&json!("jobs"), &json!(false), &json!("error")));
    assert_eq!((&errors[0]["context"]["job"], &errors[0]["context"]["attempt"]), (&json!("CountWords"), &json!(2)));
    assert_eq!(errors[0]["context"]["job_id"], events[1].payload["id"]);
}

#[tokio::test]
async fn channels() {
    let site = site("cable", |_| {}, |app| app).await;
    let work = async {
        let cable = site.cable().await;
        let room = cable.subscribe("RoomChannel", json!({ "room": 1, "password": "x" })).await;
        room.perform("speak", json!({ "text": "Hi", "token": "abc" })).await;
        room.perform("break", json!({})).await;
        assert!(cable.try_subscribe("RoomChannel", json!({ "room": "closed" })).await.is_none());
        cable.disconnect().await;
    };
    let ((_, events), errors) = site.capture_errors(site.capture_events("cable", work)).await;
    assert_eq!(names(&events), ["subscribe.cable", "perform_action.cable", "perform_action.cable", "subscribe.cable"]);
    assert_eq!(events[0].payload, json!({ "channel": "RoomChannel", "params": { "room": 1, "password": "[FILTERED]" } }));
    let spoken = json!({ "channel": "RoomChannel", "action": "speak", "params": { "text": "Hi", "token": "[FILTERED]" } });
    assert_eq!(events[1].payload, spoken);
    assert_eq!((&events[1].context["channel"], &events[1].context["action"]), (&json!("RoomChannel"), &json!("speak")));
    assert!(events[1].context["request_id"].is_string() && events[0].context.get("action").is_none());
    assert_eq!((events[1].error.as_deref(), events[2].error.as_deref()), (None, Some("the room is on fire")));
    assert!(events[3].error.is_some());

    // Who isn't let in is no error of the app.
    assert_eq!(errors.len(), 1);
    assert_eq!((&errors[0]["message"], &errors[0]["source"]), (&json!("the room is on fire"), &json!("cable")));
    assert_eq!(errors[0]["context"]["action"], "break");
}

#[tokio::test]
async fn caches() {
    let site = site("cache", |_| {}, |app| app).await;
    let cache = site.app().cache();
    let work = async {
        cache.write("a", "1", None).await;
        let _ = cache.read_multi::<String>(&["a", "b"]).await;
        cache.fetch("c", 1.hour(), async || Ok(7)).await.unwrap();
        cache.increment("visits", 2, None).await.unwrap();
        cache.delete("a").await;
        assert!(cache.fetch("d", None, async || Err::<i64, _>(Error::msg("no idea"))).await.is_err());
    };
    let (_, events) = site.capture_events("cache", work).await;
    let expected = [
        ("write.cache", json!({ "keys": ["a"] })),
        ("read.cache", json!({ "keys": ["a", "b"], "hits": 1 })),
        ("read.cache", json!({ "keys": ["c"], "hits": 0 })),
        ("generate.cache", json!({ "key": "c" })),
        ("write.cache", json!({ "keys": ["c"] })),
        ("increment.cache", json!({ "key": "visits", "by": 2 })),
        ("delete.cache", json!({ "keys": ["a"] })),
        ("read.cache", json!({ "keys": ["d"], "hits": 0 })),
        ("generate.cache", json!({ "key": "d" })),
    ];
    let heard: Vec<_> = events.iter().map(|event| (event.name.as_str(), event.payload.clone())).collect();
    assert_eq!(heard, expected);
    assert_eq!(events.last().unwrap().error.as_deref(), Some("no idea"));
}

#[tokio::test]
async fn a_cache_that_does_not_work() {
    let site = site("no_cache", |config| config.cache.store = "broken".into(), |app| app).await;
    let work = async { site.app().cache().fetch("c", 1.hour(), async || Ok(7)).await };
    let (value, errors) = site.capture_errors(work).await;
    assert_eq!(value.unwrap(), 7, "the app goes on");
    assert_eq!(errors.len(), 2);
    for error in &errors {
        assert_eq!((&error["source"], &error["severity"], &error["handled"]), (&json!("cache"), &json!("warning"), &json!(true)));
        assert_eq!(error["message"], "the cache can't be reached");
    }
    let (page, errors) = site.capture_errors(site.get("/limited")).await;
    page.assert_ok();
    assert_eq!((errors.len(), &errors[0]["context"]["action"]), (1, &json!("limited")));
}

#[tokio::test]
async fn files() {
    let site = site("files", |_| {}, |app| app).await;
    let work = async {
        let cover = noolara::storage::Attachable::new("cover.txt", "Once upon a time");
        let mut post = Post { title: "With a cover".into(), cover: cover.into(), ..Default::default() };
        post.save(site.db()).await.unwrap();
        let blob = post.cover.required().unwrap().blob().clone();
        site.app().storage().download(&blob).await.unwrap();
        post.destroy(site.db()).await.unwrap();
        site.app().jobs().perform_enqueued().await.unwrap();
        blob
    };
    let (blob, events) = site.capture_events("storage", work).await;
    assert_eq!(names(&events), ["upload.storage", "download.storage", "delete.storage"]);
    assert!(events.iter().all(|event| event.payload == json!({ "service": "files", "key": blob.key })));
    assert_eq!(events[2].context["job"], PurgeJob::job_name());
}

#[tokio::test]
async fn errors_of_requests() {
    let site = site("errors", |_| {}, |app| app).await;
    let (page, errors) = site.capture_errors(site.get("/broken?visitor=ada")).await;
    let page = page.assert_status(500);
    assert_eq!(errors.len(), 1);
    let context = json!({
        "request_id": page.header("x-request-id"), "method": "GET", "path": "/broken", "controller": "posts", "action": "broken", "visitor": "ada",
    });
    let report = json!({
        "kind": "error", "message": "the disk is full", "severity": "error", "handled": false, "source": "controller", "context": context,
    });
    assert_eq!(errors[0], report);

    // What the visitor has done wrong isn't an error of the app.
    for path in ["/broken?how=found", "/nowhere", "/posts?visitor=burglar"] {
        assert!(site.capture_errors(site.get(path)).await.1.is_empty(), "{path}");
    }
    let (_, errors) = site.capture_errors(site.get("/broken?how=panic")).await;
    assert_eq!((errors.len(), errors[0]["message"].as_str().unwrap().contains("ouch")), (1, true));

    // The app has dealt with it, or it knows more than the framework.
    let (page, errors) = site.capture_errors(site.get("/broken?how=handled")).await;
    page.assert_ok();
    assert_eq!((errors.len(), &errors[0]["handled"], &errors[0]["severity"]), (1, &json!(true), &json!("warning")));
    assert_eq!((&errors[0]["source"], &errors[0]["message"]), (&json!("application"), &json!("there is nothing to count")));
    let (page, errors) = site.capture_errors(site.get("/broken?how=reported")).await;
    page.assert_status(500);
    assert_eq!((errors.len(), &errors[0]["handled"], &errors[0]["source"]), (1, &json!(false), &json!("application")), "but only once");
    // In tests, what nobody expects is an error.
    let (page, errors) = site.capture_errors(site.get("/broken?how=unexpected")).await;
    page.assert_status(500);
    assert_eq!((errors.len(), &errors[0]["source"]), (1, &json!("controller")));
}

#[tokio::test]
async fn errors_elsewhere() {
    let site = site("elsewhere", |_| {}, |app| app).await;
    // A callback that fails after the transaction has failed: nobody would hear of it.
    let work = site.db().transaction(async |tx| {
        Post { title: "Trouble".into(), ..Default::default() }.save(&tx).await?;
        Err::<(), _>(Error::msg("something else"))
    });
    let ((done, events), errors) = site.capture_errors(site.capture_events("transaction.record", work)).await;
    assert_eq!(done.unwrap_err().to_string(), "something else");
    assert_eq!((&events[0].payload["outcome"], events[0].error.as_deref()), (&json!("rollback"), Some("something else")));
    assert_eq!((errors.len(), &errors[0]["source"]), (1, &json!("record")));
    assert_eq!(errors[0]["message"], "the rollback has a problem of its own");

    // An app can say more about an error than that it has happened.
    let work = async {
        let error = Error::Unauthorized;
        ErrorReport::new(&error).severity(Severity::Info).source("import").with("file", "prices.csv").send();
        monitoring::report(&Error::Forbidden);
    };
    let (_, errors) = site.capture_errors(current::scope(work)).await;
    assert_eq!((&errors[0]["severity"], &errors[0]["source"]), (&json!("info"), &json!("import")));
    assert_eq!((&errors[0]["context"], &errors[1]["context"]), (&json!({ "file": "prices.csv" }), &json!({})));
    assert_eq!((&errors[0]["kind"], &errors[1]["kind"]), (&json!("unauthorized"), &json!("forbidden")));
}

#[tokio::test]
async fn subscribers() {
    let (heard, reported) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let (all, count) = (heard.clone(), reported.clone());
    let site = site(
        "subscribers",
        |_| {},
        |app| {
            app.subscribe("shop", |_| panic!("this one always does it"))
                .subscribe("shop", move |event| all.lock().unwrap().push(event.clone()))
                .on_error(|_| panic!("so does this"))
                .on_error(move |_| {
                    count.fetch_add(1, Ordering::Relaxed);
                })
        },
    )
    .await;
    // The one that panics is no reason for others not to hear about it, or for the app to stop.
    monitoring::notify("sign_up.shop", json!({ "user_id": 1 }));
    let work = async { Ok(vec![1, 2]) };
    assert_eq!(monitoring::instrument("read_prices.shop", json!({ "file": "a.csv" }), work).await.unwrap(), [1, 2]);
    let work = async { Err::<(), _>(Error::msg("no such file")) };
    assert!(monitoring::instrument("read_prices.shop", (), work).await.is_err());
    {
        let mut import = monitoring::start("import.shop");
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        import.set("lines", 2);
        assert_eq!(heard.lock().unwrap().len(), 3, "it isn't over yet");
    }
    monitoring::notify("sign_up.market", ());
    let events = std::mem::take(&mut *heard.lock().unwrap());
    assert_eq!(names(&events), ["sign_up.shop", "read_prices.shop", "read_prices.shop", "import.shop"]);
    assert_eq!((&events[0].payload["user_id"], events[2].error.as_deref()), (&json!(1), Some("no such file")));
    assert!(events[3].payload == json!({ "lines": 2 }) && events[3].duration.as_millis() >= 3);
    let json = json!(events[3]);
    assert!(json["milliseconds"].as_f64() >= Some(3.0) && json["name"] == "import.shop" && json.get("error").is_none());

    site.get("/broken").await.assert_status(500);
    assert_eq!(reported.load(Ordering::Relaxed), 1);

    // One that is only there for a while.
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    let subscriber = site.app().subscribe("sql.record", move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
    });
    let subscriber = subscriber.unwrap();
    Post::all(site.db()).await.unwrap();
    drop(subscriber);
    Post::all(site.db()).await.unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 1);

    // Names that nobody will ever hear of.
    assert!(site.app().subscribe("sql.records", |_| ()).is_ok(), "an app may have its own");
    let wrong = site.app().subscribe("sql.active_record", |_| ()).err().unwrap().to_string();
    assert!(wrong.contains("did you mean sql.record?"), "{wrong}");
    let app = Application::with_config(Config::defaults(Environment::Test)).subscribe("deliverd.mailer", |_| ()).build().await;
    assert!(app.err().unwrap().to_string().contains("did you mean deliver.mailer?"));
}

#[tokio::test]
async fn what_belongs_to_a_request() {
    let site = site("tasks", |_| {}, |app| app).await;
    let app = site.app();
    let work = app.scope(async {
        monitoring::set_context("order", 7);
        // It's started by the same work, wherever it runs.
        let task = async { monitoring::notify("packed.shop", ()) };
        tokio::spawn(app.scope(task)).await.unwrap();
        current::scope(async { monitoring::notify("sent.shop", ()) }).await;
    });
    let (_, events) = site.capture_events("shop", work).await;
    assert_eq!(events.iter().map(|event| event.context.clone()).collect::<Vec<_>>(), [json!({ "order": 7 }), json!({ "order": 7 })]);
    let (_, events) = site.capture_events("shop", async { monitoring::notify("sent.shop", ()) }).await;
    assert_eq!(events[0].context, json!({}));
}

#[tokio::test]
async fn statements_say_where_they_come_from() {
    let mut config = Config::defaults(Environment::Test);
    config.app_name = "Blog".into();
    config.database.url = support::database("monitoring_query_tags").await.url().to_string();
    config.database.query_tags = ["application", "controller", "action", "visitor", "tenant"].map(String::from).into();
    let app = Application::with_config(config).routes(|r| {
        r.controller::<PostsController>(|r| {
            r.get("/statement", PostsController::statement);
        });
    });
    let client = TestClient::new(app.build().await.unwrap());
    let (page, events) = client.capture_events("sql.record", client.get("/statement?visitor=Ada%20*/")).await;
    let tags = " /*application='Blog',controller='posts',action='statement',visitor='Ada%20%2A%2F'*/";
    let page = page.assert_ok();
    assert!(page.body.ends_with(if support::is_server() { tags } else { "tell" }), "{}", page.body);
    // Everybody else knows it anyway.
    let sql = one(&events, "sql.record").payload["sql"].to_string();
    assert!(sql.starts_with("\"SELECT ") && !sql.contains("Blog"), "{sql}");

    // Nothing comes after a semicolon, and scripts are left alone.
    let db = client.db();
    assert_eq!(db.scalar::<i64>("SELECT 1;", &[]).await.unwrap(), 1);
    db.execute_batch("CREATE TABLE a (b INTEGER); INSERT INTO a (b) VALUES (7);").await.unwrap();
    assert_eq!(db.scalar::<i64>("SELECT b FROM a -- there is one\n", &[]).await.unwrap(), 7);
}

#[tokio::test]
async fn tasks() {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let all = errors.clone();
    let mut config = Config::defaults(Environment::Test);
    config.database.url = String::new();
    let app = Application::with_config(config).on_error(move |report| all.lock().unwrap().push(json!(report))).task(
        "shop:close",
        "Close the shop",
        |_, _| async {
            monitoring::set_context("shop", 3);
            Err(Error::msg("somebody is still in there"))
        },
    );
    let done = noolara::cli::run(app, vec!["shop:close".into()]).await;
    assert_eq!(done.unwrap_err().to_string(), "somebody is still in there");
    let errors = errors.lock().unwrap();
    assert_eq!((errors.len(), &errors[0]["source"], &errors[0]["handled"]), (1, &json!("task"), &json!(false)));
    assert_eq!(errors[0]["context"], json!({ "task": "shop:close", "shop": 3 }));
}

#[tokio::test]
async fn times_for_browsers() {
    let site = site("timing", |config| config.server.timing = true, |app| app).await;
    let page = site.get("/posts").await.assert_ok();
    let timing = page.header("server-timing").unwrap();
    let parts: Vec<&str> = timing.split(", ").collect();
    assert_eq!(parts.len(), 3, "{timing}");
    assert!(parts[0].starts_with("total;dur=") && parts[2].starts_with("views;dur="), "{timing}");
    assert!(parts[1].starts_with("sql;dur=") && parts[1].ends_with(";desc=\"1 query\""), "{timing}");
    assert_eq!(site.get("/broken?how=handled").await.header("server-timing").unwrap().split(", ").count(), 2);
    let quiet = self::site("no_timing", |_| {}, |app| app).await;
    assert_eq!(quiet.get("/posts").await.header("server-timing"), None, "only in development");
    assert!(Config::defaults(Environment::Development).server.timing && !Config::defaults(Environment::Production).server.timing);
}

#[tokio::test]
async fn in_production() {
    let mut config = Config::defaults(Environment::Production);
    config.database.url = String::new();
    config.secret_key_base = "0123456789".repeat(7);
    config.jobs.adapter = noolara::jobs::Adapter::Test;
    config.cable.adapter = cable::Adapter::Test;
    config.cache.store = "null".into();
    config.security.force_ssl = false;
    config.security.allowed_hosts = vec!["localhost".into()];
    let app = Application::with_config(config).routes(|r| {
        r.controller::<PostsController>(|r| {
            r.get("/broken", PostsController::broken);
        });
    });
    let client = TestClient::new(app.build().await.unwrap());
    // There it's better to go on than to stop.
    let (page, errors) = client.capture_errors(client.get("/broken?how=unexpected")).await;
    page.assert_ok().assert_contains("It goes on");
    assert_eq!((&errors[0]["message"], &errors[0]["handled"]), (&json!("nobody has thought of this"), &json!(true)));
}
