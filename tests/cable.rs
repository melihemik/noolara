//! Channels, broadcasts and pages that change by themselves, on every database.

mod support;

use noolara::cable::{self, Adapter, Broadcastable, without_broadcasts};
use noolara::config::{Config, Environment};
use noolara::prelude::*;
use noolara::record::Query;
use noolara::support::current;
use noolara::support::time::now;
use noolara::testing::{TestCable, TestClient, TestSubscription};
use serde_json::{Value as Json, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// What has happened behind the scenes.
#[derive(Default)]
struct Diary(Mutex<Vec<String>>);

impl Diary {
    fn write(app: &App, line: impl Into<String>) {
        app.state::<Arc<Diary>>().unwrap().0.lock().unwrap().push(line.into());
    }

    fn read(app: &App) -> Vec<String> {
        std::mem::take(&mut *app.state::<Arc<Diary>>().unwrap().0.lock().unwrap())
    }
}

async fn until(what: &str, is_true: impl AsyncFn() -> bool) {
    let start = Instant::now();
    while !is_true().await {
        assert!(start.elapsed() < Duration::from_secs(20), "waited in vain for {what}");
        sleep(Duration::from_millis(5)).await;
    }
}

struct Visitor {
    name: String,
}

impl cable::Connection for Visitor {
    async fn connect(c: &Context) -> noolara::Result<Self> {
        match c.session_get::<String>("user").as_deref() {
            Some("panic") => panic!("nobody has this name"),
            Some("broken") => Err(Error::msg("the database is away")),
            Some(name) => Ok(Visitor { name: name.into() }),
            None => Err(Error::Unauthorized),
        }
    }

    fn identifier(&self) -> String {
        format!("user_{}", self.name)
    }

    async fn before_command(&self) -> noolara::Result<()> {
        assert_eq!(current::get::<String>(), None, "a command starts with what the last one has left");
        current::set(self.name.clone());
        if self.name == "banned" { Err(Error::Forbidden) } else { Ok(()) }
    }

    async fn disconnected(&self) {
        Diary::write(&App::current().unwrap(), format!("{} is gone", self.name));
    }
}

#[derive(Default)]
struct RoomChannel {
    room: i64,
    spoken: u32,
}

impl RoomChannel {
    fn stream(&self) -> String {
        format!("room_{}", self.room)
    }
}

impl Channel for RoomChannel {
    async fn subscribed(&mut self, sub: &Subscription) -> noolara::Result<()> {
        sub.stream_from("rooms");
        self.room = sub.params().fetch("room")?;
        sub.transmit(&format!("Welcome to room {}", self.room))?;
        if sub.app().cable().adapter() == Adapter::Test {
            sub.app().cable().broadcast("rooms", &json!({ "opened": self.room })).await?;
        }
        if self.room == 13 {
            return Err(Error::Forbidden);
        }
        sub.stop_stream_from("rooms");
        sub.stream_from(self.stream());
        Ok(())
    }

    async fn perform(&mut self, sub: &Subscription, action: &str, data: Params) -> noolara::Result<()> {
        match action {
            "speak" => {
                self.spoken += 1;
                let text: String = data.fetch("text")?;
                let message = json!({ "from": current::get::<String>(), "text": text, "number": self.spoken });
                App::current()?.cable().broadcast(self.stream(), &message).await
            }
            "receive" => sub.transmit(&data.to_value()),
            "streams" => sub.transmit(&sub.streams()),
            "panic" => panic!("oh no"),
            "leave" => {
                sub.stop_all_streams();
                Ok(())
            }
            "hear_others" => {
                sub.stop_stream_from(self.stream());
                let me = sub.connection::<Visitor>()?.name.clone();
                sub.stream_from_with(self.stream(), move |message| match message["text"].as_str() {
                    Some("panic") => panic!("I can't hear this"),
                    _ => (message["from"] != me).then(|| message["text"].clone()),
                });
                Ok(())
            }
            "tick" => {
                self.spoken += 1;
                sub.transmit(&self.spoken)
            }
            "clock" => {
                sub.periodically(chrono::Duration::milliseconds(5), "tick");
                Ok(())
            }
            _ => Err(Error::ActionNotFound(action.into())),
        }
    }

    async fn unsubscribed(&mut self, sub: &Subscription) {
        assert_eq!(sub.streams(), Vec::<String>::new());
        Diary::write(sub.app(), format!("somebody has left room {}", self.room));
        if self.room == 7 {
            panic!("and has broken the door");
        }
    }
}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    title: String,
}

impl Model for Post {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Comment {
    id: Id,
    post_id: i64,
    body: String,
}

impl Model for Comment {
    async fn after_commit(&self, _db: &Db) -> noolara::Result<()> {
        self.broadcast_to((Post::dom_id_for(self.post_id), "comments")).changes().await
    }
}

fn comment_on(post: &Post, body: &str) -> Comment {
    Comment { post_id: post.id.unwrap(), body: body.into(), ..Default::default() }
}

/// Hears about posts by the key in its parameters.
#[derive(Default)]
struct PostChannel;

impl Channel for PostChannel {
    async fn subscribed(&mut self, sub: &Subscription) -> noolara::Result<()> {
        sub.stream_for(&Post::find(sub.db()?, sub.params().id()?).await?);
        Ok(())
    }
}

struct CreatePosts;

impl Migration for CreatePosts {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreatePosts"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("posts", |t| {
            t.string("title").not_null();
        });
        s.create_table("comments", |t| {
            t.references("post").not_null();
            t.string("body").not_null();
        });
    }
}

const VIEWS: [(&str, &str); 4] = [
    ("posts/show.html", "{{ turbo_stream_from(post, \"comments\") }}<div id=\"comments\"></div>"),
    ("posts/_post.html", "<h1 id=\"{{ dom_id(post) }}\">{{ post.title }}{% if big %}!{% endif %}</h1>"),
    ("posts/_row.html", "<tr>{{ row.title }}{{ post.title }}</tr>"),
    ("comments/_comment.html", "<p id=\"{{ dom_id(comment) }}\">{{ comment.body }}</p>"),
];

fn application(root: &Path, db: Option<&Db>, adapter: Adapter) -> Application {
    for (file, source) in VIEWS {
        let file = root.join("app/views").join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, source).unwrap();
    }
    let mut config = Config::defaults(Environment::Test);
    (config.root, config.cable.adapter, config.cable.poll_interval_ms) = (root.to_path_buf(), adapter, 20);
    config.database.url = String::new();
    let app = Application::with_config(config)
        .migrations(vec![Box::new(CreatePosts)])
        .channel::<RoomChannel>()
        .channel::<PostChannel>()
        .manage(Arc::new(Diary::default()))
        .routes(|r| {
            r.post("/login/:name", |c: Context| async move {
                c.session_set("user", c.param("name"));
                Ok(Response::text("Welcome"))
            });
            r.get("/posts/:id", |c: Context| async move {
                let post = Post::find(c.db()?, c.params().id()?).await?;
                c.render("posts/show", context! { post })
            });
            r.post("/posts/:id/refresh", |c: Context| async move {
                let post = Post::find(c.db()?, c.params().id()?).await?;
                post.broadcast_to(&post).refresh().await?;
                TurboStream::new().remove("a").refresh().broadcast_to(&post).await?;
                Ok(Response::text("Done"))
            });
        });
    match db {
        Some(db) => app.database(db.clone()),
        None => app,
    }
}

/// A client of an app without a database.
async fn client(root: &Path) -> TestClient {
    TestClient::build(application(root, None, Adapter::Test).cable_connection::<Visitor>()).await.unwrap()
}

async fn sign_in(client: &TestClient, name: &str) -> TestCable {
    client.request(Request::new("POST", &format!("/login/{name}"))).await.assert_ok();
    client.cable().await
}

async fn room(cable: &TestCable, room: i64) -> TestSubscription {
    let subscription = cable.subscribe("RoomChannel", json!({ "room": room })).await;
    assert_eq!(subscription.receive().await, json!(format!("Welcome to room {room}")));
    let more = subscription.received().await;
    assert!(more.is_empty() || more == [json!({ "opened": room })], "{more:?}");
    subscription
}

#[tokio::test]
async fn conversations() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path()).await;
    let app = client.app().clone();
    let (ada, bob) = (sign_in(&client, "ada").await, sign_in(&client, "bob").await);
    let (ada, bob, other_room) = (room(&ada, 1).await, room(&bob, 1).await, room(&bob, 2).await);
    assert_eq!((app.cable().connection_count(), app.cable().subscriber_count("room_1")), (2, 2));

    // Each subscription remembers its own things.
    ada.perform("speak", json!({ "text": "Hi" })).await;
    ada.perform("speak", json!({ "text": "Anybody there?" })).await;
    bob.perform("speak", json!({ "text": "Yes" })).await;
    let said = [("ada", "Hi", 1), ("ada", "Anybody there?", 2), ("bob", "Yes", 1)];
    let said = said.map(|(from, text, number)| json!({ "from": from, "text": text, "number": number }));
    assert_eq!(ada.received().await, said);
    assert_eq!(bob.received().await, said);
    assert_eq!(other_room.received().await, Vec::<Json>::new());
    assert_eq!(app.cable().broadcasts("room_1"), said);

    // `send` is for data without an action.
    ada.send(json!({ "x": [1, null] })).await;
    assert_eq!(ada.received().await, [json!({ "x": [1, null] })]);

    // Mistakes only show in the log.
    for action in ["missing", "panic", "speak"] {
        ada.perform(action, json!({})).await;
    }
    ada.send(json!("text")).await;
    ada.perform("streams", json!({})).await;
    assert_eq!(ada.received().await, [json!(["room_1"])]);

    // Messages can be changed or held back for a subscription.
    ada.perform("hear_others", json!({})).await;
    bob.perform("leave", json!({})).await;
    for text in ["one", "panic", "two"] {
        ada.perform("speak", json!({ "text": text })).await;
        bob.perform("speak", json!({ "text": format!("{text}!") })).await;
    }
    assert_eq!(ada.received().await, [json!("one!"), json!("panic!"), json!("two!")]);
    assert_eq!(bob.received().await, Vec::<Json>::new());

    assert_eq!(Diary::read(&app), Vec::<String>::new());
    ada.clone().unsubscribe().await;
    assert_eq!(Diary::read(&app), ["somebody has left room 1"]);
    assert_eq!(app.cable().subscriber_count("room_1"), 0);
    // There is no such subscription any more.
    ada.perform("speak", json!({ "text": "Bye" })).await;
    assert_eq!(app.cable().broadcasts("room_1").iter().filter(|message| message["text"] == "Bye").count(), 0);
}

#[tokio::test]
async fn subscriptions() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path()).await;
    let app = client.app().clone();
    let cable = sign_in(&client, "ada").await;
    for (channel, params) in [
        ("RoomChannel", json!({ "room": 13 })),
        ("RoomChannel", json!({ "room": "one" })),
        ("RoomChannel", json!({})),
        ("Missing", json!({ "room": 1 })),
        ("PostChannel", json!({ "id": 1 })),
        ("Turbo::StreamsChannel", json!({ "signed_stream_name": "room_1" })),
        ("Turbo::StreamsChannel", json!({})),
    ] {
        assert!(cable.try_subscribe(channel, params.clone()).await.is_none(), "{channel} {params}");
    }
    assert_eq!(app.cable().subscriber_count("rooms"), 0, "those that were rejected hear nothing");
    assert_eq!(Diary::read(&app), Vec::<String>::new());

    // Browsers ask again if there is no answer. That doesn't open the room twice.
    let first = room(&cable, 7).await;
    let again = cable.subscribe("RoomChannel", json!({ "room": 7 })).await;
    assert_eq!(app.cable().subscriber_count("room_7"), 1);
    assert_eq!(again.received().await, Vec::<Json>::new());
    let second = room(&cable, 8).await;
    first.perform("clock", json!({})).await;
    let ticks = [first.receive().await, first.receive().await, first.receive().await];
    assert_eq!(ticks, [1, 2, 3].map(Json::from));
    first.unsubscribe().await;
    second.perform("streams", json!({})).await;
    assert_eq!(second.receive().await, json!(["room_8"]));
    assert_eq!(Diary::read(&app), ["somebody has left room 7"], "and nobody minds the door");

    cable.disconnect().await;
    assert_eq!(Diary::read(&app), ["somebody has left room 8", "ada is gone"]);
    assert_eq!(app.cable().connection_count(), 0);
}

#[tokio::test]
async fn identities() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path()).await;
    let app = client.app().clone();
    assert_eq!(client.try_cable().await.err().as_deref(), Some("unauthorized"));
    for name in ["broken", "panic"] {
        client.request(Request::new("POST", &format!("/login/{name}"))).await.assert_ok();
        assert_eq!(client.try_cable().await.err().as_deref(), Some("server_error"), "{name}");
    }
    assert_eq!(app.cable().connection_count(), 0);

    let banned = sign_in(&client, "banned").await;
    banned.disconnect().await;
    let (ada, bob) = (sign_in(&client, "ada").await, sign_in(&client, "bob").await);
    let _room = room(&ada, 1).await;
    app.cable().disconnect("user_ada").await.unwrap();
    assert_eq!(ada.closed().await, "remote");
    until("the end", async || app.cable().connection_count() == 1).await;
    assert_eq!(Diary::read(&app), ["banned is gone", "somebody has left room 1", "ada is gone"]);
    let _room = room(&bob, 1).await;
}

#[tokio::test]
async fn those_who_cannot_keep_up() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path()).await;
    let app = client.app().clone();
    let (ada, bob) = (sign_in(&client, "ada").await, sign_in(&client, "bob").await);
    let (_slow, fast) = (room(&ada, 1).await, room(&bob, 1).await);
    // Many messages are no problem, but there is an end to it.
    for number in 0..5000 {
        app.cable().broadcast("room_1", &number).await.unwrap();
    }
    for number in 0..5000 {
        assert_eq!(fast.receive().await, json!(number));
    }
    let picture = "x".repeat(1 << 20);
    for _ in 0..4 {
        assert_eq!(app.cable().subscriber_count("room_1"), 2);
        app.cable().broadcast("room_1", &picture).await.unwrap();
        assert_eq!(fast.receive().await, json!(picture));
    }
    assert_eq!(ada.closed().await, "too_slow");
}

#[tokio::test]
async fn broadcasts_belong_to_the_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let db = support::database("cable_transaction").await;
    let client = TestClient::build(application(dir.path(), Some(&db), Adapter::Test)).await.unwrap();
    let cable = client.app().cable();
    let post = Post::create(&db, Post { title: "Hello".into(), ..Default::default() }).await.unwrap();
    let page = client.cable().await.subscribe("PostChannel", json!({ "id": post.id })).await;

    let failed: noolara::Result<()> = db
        .transaction(|_| async {
            client.app().scope(PostChannel::broadcast_to(&post, "never")).await?;
            Err(Error::msg("rolled back"))
        })
        .await;
    assert!(failed.is_err());
    let committed = db.transaction(|_| async {
        cable.broadcast(PostChannel::broadcasting_for(&post), "one").await?;
        client.app().scope(PostChannel::broadcast_to(&post, &json!({ "two": 2 }))).await?;
        assert_eq!(page.received().await, Vec::<Json>::new(), "nobody else can see it yet");
        Ok(())
    });
    committed.await.unwrap();
    assert_eq!(page.received().await, [json!("one"), json!({ "two": 2 })]);
    assert_eq!(cable.broadcasts(format!("post:post_{}", post.id)), [json!("one"), json!({ "two": 2 })]);
    cable.clear_broadcasts();
    assert_eq!(cable.broadcasts(PostChannel::broadcasting_for(&post)), Vec::<Json>::new());
    PostChannel::broadcast_to(&post, "one").await.unwrap();
    assert_eq!(cable.broadcasts(PostChannel::broadcasting_for(&post)), [json!("one")], "tests have the app of their client");
}

#[tokio::test]
async fn records_change_pages() {
    let dir = tempfile::tempdir().unwrap();
    let db = support::database("cable_records").await;
    let client = TestClient::build(application(dir.path(), Some(&db), Adapter::Test)).await.unwrap();
    let app = client.app().clone();
    let post = Post::create(&db, Post { title: "Hello".into(), ..Default::default() }).await.unwrap();
    let page = client.get(&format!("/posts/{}", post.id)).await.assert_ok().body;
    let signed = page.split("signed-stream-name=\"").nth(1).unwrap().split('"').next().unwrap();
    let page = client.cable().await.subscribe("Turbo::StreamsChannel", json!({ "signed_stream_name": signed })).await;

    let work = app.scope(async {
        let mut comment = Comment::create(&db, comment_on(&post, "<First>")).await?;
        comment.body = "Second".into();
        comment.save(&db).await?;
        without_broadcasts(async { comment.touch(&db).await.ok() }).await;
        without_broadcasts(Comment::create(&db, comment_on(&post, "Import"))).await?;
        assert!(comment.is_persisted() && !comment.is_destroyed());
        comment.destroy(&db).await?;
        assert!(!comment.is_persisted() && comment.is_destroyed() && !comment.is_new_record());
        Ok::<_, Error>(comment.dom_id())
    });
    let id = work.await.unwrap();
    assert_eq!(
        page.received().await,
        [
            json!(format!(
                r#"<turbo-stream action="append" target="comments"><template><p id="{id}">&lt;First&gt;</p></template></turbo-stream>"#
            )),
            json!(format!(r#"<turbo-stream action="replace" target="{id}"><template><p id="{id}">Second</p></template></turbo-stream>"#)),
            json!(format!(r#"<turbo-stream action="remove" target="{id}"></turbo-stream>"#)),
        ]
    );

    // Everything can be chosen.
    let shown = post.dom_id();
    let work = app.scope(async {
        let post = || post.broadcast_to("list");
        post().target("top").append().await?;
        post().partial("posts/row").prepend().await?;
        post().locals(context! { big => true }).before("last").await?;
        post().after("first").await?;
        post().update().await?;
        post().target("best").remove().await?;
        post().refresh().await?;
        post().newest_first().changes().await?;
        Ok::<_, Error>(())
    });
    work.await.unwrap();
    let (html, target) = (format!("<h1 id=\"{shown}\">Hello</h1>"), |target: &str| format!("target=\"{target}\""));
    let expected = [
        ("append", target("top"), Some(html.clone())),
        ("prepend", target("posts"), Some("<tr>HelloHello</tr>".into())),
        ("before", target("last"), Some(html.replace("Hello", "Hello!"))),
        ("after", target("first"), Some(html.clone())),
        ("update", target(&shown), Some(html.clone())),
        ("remove", target("best"), None),
        ("refresh", String::new(), None),
        ("prepend", target("posts"), Some(html)),
    ];
    let expected = expected.map(|(action, target, html)| {
        let html = html.map(|html| format!("<template>{html}</template>")).unwrap_or_default();
        let target = if target.is_empty() { target } else { format!(" {target}") };
        json!(format!("<turbo-stream action=\"{action}\"{target}>{html}</turbo-stream>"))
    });
    assert_eq!(app.cable().broadcasts("list"), expected);

    // Turbo knows its own requests, and doesn't load a page twice.
    let request = Request::new("POST", &format!("/posts/{}/refresh", post.id)).with_header("x-turbo-request-id", "abc\"");
    client.request(request).await.assert_ok();
    let refresh = "<turbo-stream action=\"refresh\" request-id=\"abc&quot;\"></turbo-stream>";
    let removed = format!("<turbo-stream action=\"remove\" target=\"a\"></turbo-stream>\n{refresh}");
    assert_eq!(app.cable().broadcasts(&post), [json!(refresh), json!(removed)]);

    // What the test does itself is heard as well.
    Comment::create(&db, comment_on(&post, "Quiet")).await.unwrap().destroy(&db).await.unwrap();
    assert_eq!(page.received().await.len(), 2);
}

fn messages() -> Query<()> {
    Query::table("noolara_cable_messages")
}

#[tokio::test]
async fn processes_share_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = support::database("cable_processes").await;
    let build = async || {
        let app = application(dir.path(), Some(&db), Adapter::Database).cable_connection::<Visitor>();
        TestClient::build(app).await.unwrap()
    };
    let (one, two) = (build().await, build().await);
    let old = [("stream", "room_1".into()), ("message", "\"old\"".into()), ("created_at", (now() - 2.hours()).into())];
    messages().insert(&db, &old).await.unwrap();
    let (ada, bob) = (sign_in(&one, "ada").await, sign_in(&two, "bob").await);
    let (ada_room, bob_room) = (room(&ada, 1).await, room(&bob, 1).await);

    ada_room.perform("speak", json!({ "text": "Hi" })).await;
    bob_room.perform("speak", json!({ "text": "Hello" })).await;
    for room in [&ada_room, &bob_room] {
        let heard = [room.receive().await, room.receive().await].map(|message| message["text"].clone());
        assert_eq!(heard, ["Hi", "Hello"], "everybody hears everything once and in the same order");
    }
    let rows: Vec<String> = messages().order("id").pluck(&db, "message").await.unwrap();
    assert!(!rows.contains(&"\"old\"".to_string()), "nobody needs this any more: {rows:?}");

    // Transactions don't end in the order in which they have got their numbers.
    let last: i64 = messages().maximum(&db, "id").await.unwrap().unwrap();
    let insert = async |id: i64| {
        let row = [("id", id.into()), ("stream", "room_1".into()), ("message", id.to_string().into()), ("created_at", now().into())];
        messages().insert(&db, &row).await.unwrap();
    };
    insert(last + 3).await;
    assert_eq!((ada_room.receive().await, bob_room.receive().await), (json!(last + 3), json!(last + 3)));
    insert(last + 1).await;
    insert(last + 2).await;
    for room in [&ada_room, &bob_room] {
        assert_eq!([room.receive().await, room.receive().await], [json!(last + 1), json!(last + 2)]);
        assert_eq!(room.received().await, Vec::<Json>::new());
    }

    if db.dialect() == noolara::record::db::Dialect::Postgres {
        // It doesn't know about these numbers.
        let sql = "SELECT setval(pg_get_serial_sequence('noolara_cable_messages', 'id'), ?)";
        db.fetch_one(sql, &[(last + 3).into()]).await.unwrap();
    }

    // Many at once, more than are read at a time.
    let rows = (0..1200).map(|n: i64| vec!["room_1".into(), n.to_string().into(), now().into()]);
    messages().insert_rows(&db, &["stream", "message", "created_at"], &rows.collect::<Vec<Vec<Value>>>()).await.unwrap();
    for n in 0..1200 {
        assert_eq!(ada_room.receive().await, json!(n));
    }

    two.app().cable().disconnect("user_ada").await.unwrap();
    assert_eq!(ada.closed().await, "remote");
    until("the end", async || one.app().cable().connection_count() == 0).await;

    // Nobody reads for the first one now, and what is sent in the meantime isn't for those who
    // come later.
    sleep(Duration::from_millis(100)).await;
    two.app().cable().broadcast("room_1", "missed").await.unwrap();
    let ada = sign_in(&one, "ada").await;
    let ada_room = room(&ada, 1).await;
    two.app().cable().broadcast("room_1", "heard").await.unwrap();
    assert_eq!(ada_room.receive().await, json!("heard"));
}

#[tokio::test]
async fn mistakes_in_the_configuration() {
    #[derive(Default)]
    struct Another;
    impl Channel for Another {
        fn channel_name() -> String {
            "RoomChannel".into()
        }
        async fn subscribed(&mut self, _sub: &Subscription) -> noolara::Result<()> {
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let error = async |app: Application| app.build().await.err().map(|error| error.to_string()).unwrap_or_default();
    let twice = error(application(dir.path(), None, Adapter::Async).channel::<Another>()).await;
    assert!(twice.contains("there are two channels RoomChannel"), "{twice}");
    let no_database = error(application(dir.path(), None, Adapter::Database)).await;
    assert!(no_database.contains("needs a database"), "{no_database}");
}
