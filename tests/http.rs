//! Full-stack tests: routing, controllers, views, sessions, flash, CSRF, jobs,
//! mailers, storage and ActionCable.

use noolara::config::Config;
use noolara::jobs::JobStats;
use noolara::prelude::*;
use noolara::testing::TestClient;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize, Model)]
pub struct Article {
    pub id: Option<i64>,
    #[validates(presence, length(max = 40))]
    pub title: String,
    pub body: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl noolara::record::Model for Article {}

struct CreateArticles;
impl Migration for CreateArticles {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreateArticles"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("articles", |t| {
            t.string("title").not_null();
            t.text("body").not_null().default("");
            t.timestamps();
        });
    }
}

pub struct ArticlesController;

impl Controller for ArticlesController {
    async fn before_action(c: &mut Context) -> noolara::Result<()> {
        if c.action_in(&["new", "create", "destroy"]) && c.session_get::<String>("user").is_none() {
            return Err(Error::halt(Response::redirect("/login").alert("Please sign in")));
        }
        Ok(())
    }
}

impl Resource for ArticlesController {
    async fn index(c: Context) -> noolara::Result<Response> {
        let articles = Article::all(c.db()?).await?;
        if c.wants_json() {
            return c.json(&articles);
        }
        c.render("articles/index", context! { articles })
    }

    async fn show(c: Context) -> noolara::Result<Response> {
        let article = Article::find(c.db()?, c.id()?).await?;
        c.render("articles/show", context! { article })
    }

    async fn new(c: Context) -> noolara::Result<Response> {
        c.render("articles/new", context! { article => Article::default() })
    }

    async fn create(c: Context) -> noolara::Result<Response> {
        let params = c.params().require("article")?.permit(&["title", "body"]);
        let mut article = Article::new_from(&params)?;
        match article.save(c.db()?).await {
            Ok(()) => {
                c.app().jobs().perform_later(ArticleCreated { id: article.id.unwrap() }).await?;
                Ok(c.redirect_to(c.path_for("article", &[&article.id.unwrap()])?).notice("Article was successfully created."))
            }
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "articles/new", context! { article, errors => errors.to_json() }),
            Err(e) => Err(e),
        }
    }

    async fn destroy(c: Context) -> noolara::Result<Response> {
        let article = Article::find(c.db()?, c.id()?).await?;
        article.destroy(c.db()?).await?;
        Ok(c.redirect_to("/articles").notice("Deleted"))
    }
}

#[derive(Serialize, Deserialize)]
struct ArticleCreated {
    id: i64,
}

impl Job for ArticleCreated {
    async fn perform(self, app: App) -> noolara::Result<()> {
        let mail = app.mailer().mail().to("editor@example.com").subject(format!("Article {} created", self.id)).text("New article");
        app.mailer().deliver(mail).await
    }
}

pub struct ChatChannel;

impl Channel for ChatChannel {
    async fn subscribed(sub: &mut Subscription) -> noolara::Result<()> {
        let room = sub.param("room").ok_or_else(|| Error::msg("room required"))?;
        sub.stream_from(&format!("chat_{room}"));
        Ok(())
    }

    async fn receive(sub: &Subscription, data: serde_json::Value) -> noolara::Result<()> {
        let room = sub.param("room").unwrap_or_default();
        sub.app().cable().broadcast(&format!("chat_{room}"), &data);
        Ok(())
    }
}

fn write(root: &Path, path: &str, content: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

fn setup_views(root: &Path) {
    write(
        root,
        "app/views/layouts/application.html",
        "<!DOCTYPE html><html><head><title>{{ content_for('title') or 'Blog' }}</title>{{ csrf_meta_tags() }}</head>\
         <body>{% if notice %}<p class=\"notice\">{{ notice }}</p>{% endif %}{% if alert %}<p class=\"alert\">{{ alert }}</p>{% endif %}{{ content }}</body></html>",
    );
    write(
        root,
        "app/views/articles/index.html",
        "{{ provide('title', 'Articles') }}<h1>Articles</h1>{{ render('article', collection=articles) }}",
    );
    write(
        root,
        "app/views/articles/_article.html",
        "<li id=\"article_{{ article.id }}\">{{ link_to(article.title, article_path(article)) }}</li>",
    );
    write(root, "app/views/articles/show.html", "<h1>{{ article.title }}</h1><p>{{ article.body | simple_format }}</p>");
    write(
        root,
        "app/views/articles/new.html",
        "{% set f = form_with(model=article, scope='article', url=articles_path(), errors=errors) %}\
         {{ f.start() }}{{ f.error_messages() }}{{ f.label('title') }}{{ f.text_field('title') }}{{ f.text_area('body') }}{{ f.submit() }}{{ f.end() }}",
    );
    write(root, "public/robots.txt", "User-agent: *");
}

async fn client(root: &Path) -> TestClient {
    setup_views(root);
    let config = Config::test(root).unwrap();
    let app = Application::with_config(config)
        .configure(|c| c.security.csrf_protection = true)
        .migrations(vec![Box::new(CreateArticles)])
        .channel::<ChatChannel>()
        .routes(|r| {
            r.root(|c: Context| async move { Ok(c.redirect_to("/articles")) });
            r.get("/login", |c: Context| async move {
                c.session_set("user", "ada");
                c.flash("notice", "Signed in");
                Ok(c.redirect_to("/articles"))
            });
            r.get(
                "/whoami",
                |c: Context| async move { Ok(Response::text(c.session_get::<String>("user").unwrap_or_else(|| "nobody".into()))) },
            );
            r.resources::<ArticlesController>("articles");
            r.namespace("api", |r| {
                r.post("/echo", |c: Context| async move { c.json(&c.params().to_value()) }).skip_csrf();
            });
            r.health_check("/up");
        });
    TestClient::build(app).await.unwrap()
}

#[tokio::test]
async fn full_request_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path()).await;
    client.app().jobs().set_adapter(noolara::jobs::Adapter::Inline);
    client.app().mailer().set_delivery_method(noolara::mailer::DeliveryMethod::Test);

    // Root redirects; health check; 404s.
    client.get("/").await.assert_redirected_to("/articles");
    client.get("/up").await.assert_ok();
    client.get("/nope").await.assert_status(404);
    client.get_json("/nope").await.assert_status(404).assert_contains("\"error\"");
    client.delete("/up").await.assert_status(405);

    // Filters redirect anonymous users, flash shows up once.
    let res = client.get("/articles/new").await.assert_redirected_to("/login");
    let res = client.follow_redirect(&res).await.assert_redirected_to("/articles");
    let page = client.follow_redirect(&res).await.assert_ok().assert_contains("<p class=\"notice\">Signed in</p>");
    assert!(page.body.contains("<title>Articles</title>"));
    client.get("/articles").await.assert_not_contains("Signed in");
    client.get("/whoami").await.assert_contains("ada");

    // CSRF: posting without a token is rejected.
    client.post_form("/articles", &[("article[title]", "Nope")]).await.assert_status(422);

    // Form with token; validation errors re-render with 422.
    let form = client.get("/articles/new").await.assert_ok();
    let token = form.csrf_token().expect("form has a token");
    assert!(form.body.contains("name=\"article[title]\""));
    let res = client.post_form("/articles", &[("authenticity_token", &token), ("article[title]", "")]).await;
    res.assert_status(422).assert_contains("error_explanation").assert_contains("Title can&#39;t be blank");

    // Successful create redirects to the article, runs the job and sends the mail.
    let res = client
        .post_form("/articles", &[("authenticity_token", &token), ("article[title]", "Hello"), ("article[body]", "a\nb")])
        .await
        .assert_redirected_to("/articles/1");
    let show = client.follow_redirect(&res).await.assert_ok();
    show.clone().assert_contains("Article was successfully created.").assert_contains("<h1>Hello</h1>").assert_contains("a\n<br>b");
    let mails = client.app().mailer().deliveries();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].subject, "Article 1 created");

    // Index (HTML and JSON), partial collection rendering and route helpers.
    client.get("/articles").await.assert_contains("<li id=\"article_1\"><a href=\"/articles/1\">Hello</a></li>");
    let json: serde_json::Value = client.get("/articles.json").await.assert_ok().json();
    assert_eq!(json[0]["title"], "Hello");
    client.get("/articles/99").await.assert_status(404);

    // Method override with _method=delete.
    client.post_form("/articles/1", &[("_method", "delete"), ("authenticity_token", &token)]).await.assert_redirected_to("/articles");
    assert_eq!(Article::count(client.app().db().unwrap()).await.unwrap(), 0);

    // JSON API without CSRF (skip_csrf), nested params.
    let res: serde_json::Value = client.post_json("/api/echo", &serde_json::json!({"a": {"b": 1}})).await.assert_ok().json();
    assert_eq!(res["a"]["b"], 1);

    // Security headers and request id.
    let res = client.get("/up").await;
    assert_eq!(res.header("x-frame-options"), Some("SAMEORIGIN"));
    assert!(res.header("x-request-id").is_some());

    // Tampered session cookie is ignored.
    client.clear_cookies();
    let res = client.request(Request::new("GET", "/whoami").with_header("cookie", "_test_session=garbage")).await;
    res.assert_contains("nobody");
}

#[tokio::test]
async fn jobs_mail_storage_and_cable() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path()).await;
    let app = client.app().clone();
    let db = app.db().unwrap();

    // Test adapter records jobs; database adapter persists them.
    app.jobs().set_adapter(noolara::jobs::Adapter::Test);
    app.mailer().set_delivery_method(noolara::mailer::DeliveryMethod::Test);
    app.jobs().perform_later(ArticleCreated { id: 7 }).await.unwrap();
    assert_eq!(app.jobs().enqueued().len(), 1);
    assert_eq!(app.jobs().perform_enqueued().await.unwrap(), 1);
    assert_eq!(app.mailer().deliveries()[0].subject, "Article 7 created");

    app.jobs().set_adapter(noolara::jobs::Adapter::Database);
    app.jobs().perform_later(ArticleCreated { id: 8 }).await.unwrap();
    assert_eq!(app.jobs().stats().await.unwrap(), JobStats { ready: 1, ..Default::default() });
    assert_eq!(app.jobs().work_off().await.unwrap(), 1);
    assert_eq!(app.jobs().stats().await.unwrap(), JobStats { finished: 1, ..Default::default() });
    assert_eq!(app.mailer().deliveries().len(), 2);

    // Mailer templates.
    write(dir.path(), "app/views/user_mailer/welcome.text", "Hi {{ name }}!");
    write(dir.path(), "app/views/user_mailer/welcome.html", "<p>Hi {{ name }}!</p>");
    write(dir.path(), "app/views/layouts/mailer.html", "<html><body>{{ content }}</body></html>");
    let mail = app.mailer().compose(&app, "user_mailer/welcome", context! { name => "Ada" }).unwrap().to("ada@example.com");
    assert_eq!(mail.text_body.as_deref(), Some("Hi Ada!"));
    assert_eq!(mail.html_body.as_deref(), Some("<html><body><p>Hi Ada!</p></body></html>"));

    // Storage: upload, attach, serve through a signed URL.
    let storage = app.storage();
    let blob = storage.create_blob(db, b"hello file", "notes.txt", "text/plain").await.unwrap();
    storage.attach_one(db, "Article", 1, "attachment", &blob).await.unwrap();
    let found = storage.attached_one(db, "Article", 1, "attachment").await.unwrap().unwrap();
    assert_eq!(found.filename, "notes.txt");
    let res = client.get(&blob.url(&app)).await.assert_ok();
    assert_eq!(res.body, "hello file");
    client.get("/storage/blobs/forged/notes.txt").await.assert_status(404);
    let second = storage.create_blob(db, b"v2", "v2.txt", "text/plain").await.unwrap();
    storage.attach_one(db, "Article", 1, "attachment", &second).await.unwrap();
    assert_eq!(storage.attached(db, "Article", 1, "attachment").await.unwrap().len(), 1);
    assert!(!storage.path_for(&blob.key).exists(), "replaced blob was purged");

    // ActionCable protocol.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut conn = noolara::cable::Connection::open(app.clone(), Default::default(), tx);
    assert_eq!(rx.recv().await.unwrap(), r#"{"type":"welcome"}"#);
    let identifier = r#"{"channel":"ChatChannel","room":"1"}"#;
    conn.receive(&serde_json::json!({"command": "subscribe", "identifier": identifier}).to_string()).await;
    let confirm: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(confirm["type"], "confirm_subscription");
    assert_eq!(app.cable().subscriber_count("chat_1"), 1);
    conn.receive(
        &serde_json::json!({"command": "message", "identifier": identifier, "data": "{\"action\":\"speak\",\"text\":\"hi\"}"}).to_string(),
    )
    .await;
    let msg: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(msg["message"]["text"], "hi");
    conn.receive(&serde_json::json!({"command": "subscribe", "identifier": r#"{"channel":"Missing"}"#}).to_string()).await;
    let reject: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(reject["type"], "reject_subscription");
    conn.close().await;
    assert_eq!(app.cable().subscriber_count("chat_1"), 0);

    client.get("/robots.txt").await.assert_ok().assert_contains("User-agent");
}
