//! What README.md and README.tr.md show, as an application that works. The last test compares them:
//! every line of code there has to be here, too.

use noolara::cable::Broadcastable;
use noolara::prelude::*;
use noolara::testing::TestClient;
use std::ops::Deref;

mod hello {
    #![allow(dead_code)]
    use noolara::prelude::*;

    #[tokio::main]
    async fn main() -> Result<()> {
        Application::new()?
            .routes(|r| {
                r.root(|_c: Context| async { Ok(Response::html("<h1>Hello, noolara!</h1>")) });
            })
            .run()
            .await
    }
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct User {
    pub id: Id,
    pub name: String,
    pub email: String,
    pub posts_count: i64,
    pub posts: HasMany<Post>,
}

impl Model for User {}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Post {
    pub id: Id,
    #[normalizes(squish)]
    #[validates(presence, length(max = 120), uniqueness(case_sensitive = false))]
    pub title: String,
    pub body: HasRichText,
    #[validates(content_type(in = "image/*"), size(max = "8 MB"))]
    pub cover: HasOneAttached,
    pub published_at: Option<DateTime<Utc>>,
    pub user_id: i64,
    #[belongs_to(counter_cache)]
    pub user: BelongsTo<User>,
    #[has_many(dependent = "destroy")]
    pub comments: HasMany<Comment>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Post {
    fn to_param(&self) -> String {
        format!("{}-{}", self.id, self.title.parameterize()) // /posts/1-hello-world
    }
}

impl Post {
    pub fn published() -> Query<Post> {
        Post::query().where_lte("published_at", now())
    }
}

async fn queries(db: &Db, ada: User, id: i64, params: Params) -> Result<()> {
    let page = Post::published().where_contains("title", "rust").includes("user, cover").paginate(db, 1, 20).await?;
    let post = ada.posts().create(db, Post { title: "Ideas".into(), ..Default::default() }).await?;
    let comments = post.comments().where_gt("created_at", 1.week().ago()).order_desc("id").limit(5).all(db).await?;
    let by_author: Vec<(i64, i64)> = Post::published().count_by(db, "user_id").await?;

    db.transaction(|db| async move {
        let mut post = Post::query().lock().find(&db, id).await?;
        post.update(&db, &params).await?; // validations, callbacks
        NewPostJob { post_id: id }.perform_later().await // once all of this is saved
    })
    .await?;

    assert!(page.items.is_empty() && comments.is_empty() && by_author.is_empty());
    Ok(())
}

mod m20260101000001_create_posts {
    use noolara::prelude::*;

    pub struct CreatePosts;

    impl Migration for CreatePosts {
        fn change(&self, s: &mut Schema) {
            s.create_table("posts", |t| {
                t.string("title").not_null().unique();
                t.datetime("published_at").index();
                t.references("user").not_null().foreign_key("users");
                t.timestamps();
            });
        }
    }
}

mod m20260101000000_create_others {
    use noolara::prelude::*;

    pub struct CreateOthers;

    impl Migration for CreateOthers {
        fn change(&self, s: &mut Schema) {
            s.create_table("users", |t| {
                t.string("name").not_null();
                t.string("email").not_null();
                t.integer("posts_count").not_null().default(0);
            });
            s.create_table("comments", |t| {
                t.text("body").not_null();
                t.references("post").not_null();
                t.timestamps();
            });
        }
    }
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Comment {
    pub id: Id,
    #[validates(presence)]
    pub body: String,
    pub post_id: i64,
    pub post: BelongsTo<Post>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Comment {
    async fn after_commit(&self, _db: &Db) -> Result<()> {
        // Appends, replaces or removes app/views/comments/_comment.html
        self.broadcast_to((Post::dom_id_for(self.post_id), "comments")).changes().await
    }
}

mod routes {
    use super::*;

    pub fn draw(r: &mut Router) {
        r.root(home);
        r.resources::<PostsController>("posts").nested(|r| {
            r.resources::<CommentsController>("comments").only(&["create", "destroy"]);
            r.member(|r| {
                r.post("/publish", PostsController::publish);
            });
        });
        r.namespace("admin", |r| {
            r.resources::<UsersController>("users");
        });
        r.health_check("/up");
        r.post("/session", sign_in);
    }

    async fn home(c: Context) -> Result<Response> {
        Ok(c.redirect_to(c.path_for("posts", &[])?))
    }

    async fn sign_in(c: Context) -> Result<Response> {
        let user = User::find_by(c.db()?, "email", c.param("email")).await?.ok_or(Error::Unauthorized)?;
        c.session_set("user_id", user.id);
        Ok(c.redirect_to("/"))
    }
}

pub struct UsersController;
impl Controller for UsersController {}
impl Resource for UsersController {}

pub struct CommentsController;

impl Controller for CommentsController {}

impl Resource for CommentsController {
    async fn create(c: Context) -> Result<Response> {
        let post = Post::find(c.db()?, c.id_of("post_id")?).await?;
        post.comments().create(c.db()?, Comment::new_from(&c.params().expect("comment", &["body"])?)?).await?;
        Ok(c.redirect_to(c.path_to(&post)?))
    }
}

pub struct PostsController;

impl Controller for PostsController {
    async fn before_action(c: &mut Context) -> Result<()> {
        if !c.action_in(&["index", "show"]) && c.session_get::<i64>("user_id").is_none() {
            return Err(Error::halt(c.redirect_to("/session/new").alert("Please sign in.")));
        }
        Ok(())
    }
}

impl Resource for PostsController {
    /// GET /posts, /posts.json
    async fn index(c: Context) -> Result<Response> {
        let posts = Post::published().includes("user, cover").order_desc("published_at").all(c.db()?).await?;
        c.respond_to().html(|| c.render("index", context! { posts })).json(|| c.json(&posts)).finish()
    }

    /// POST /posts
    async fn create(c: Context) -> Result<Response> {
        let mut post = Post::new_from(&c.params().expect("post", &["title", "body", "cover"])?)?;
        post.user_id = c.session_get("user_id").ok_or(Error::Unauthorized)?;
        match post.save(c.db()?).await {
            Ok(()) => Ok(c.redirect_to(c.path_to(&post)?).notice("The post is saved.")),
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "new", context! { post, errors }),
            Err(e) => Err(e),
        }
    }

    async fn new(c: Context) -> Result<Response> {
        c.render("new", context! { post => Post::default() })
    }

    async fn show(c: Context) -> Result<Response> {
        c.render("show", context! { post => Post::query().includes("body, cover, user, comments").find(c.db()?, c.id()?).await? })
    }
}

impl PostsController {
    /// POST /posts/1-hello-world/publish
    async fn publish(c: Context) -> Result<Response> {
        let mut post = Post::find(c.db()?, c.id()?).await?;
        post.published_at = Some(now());
        post.save(c.db()?).await?;
        NewPostJob { post_id: post.id.required()? }.perform_later().await?;
        Ok(c.redirect_to(c.path_to(&post)?).notice("Everybody can read it now."))
    }
}

#[derive(Serialize, Deserialize)]
pub struct NewPostJob {
    pub post_id: i64,
}

impl Job for NewPostJob {
    async fn perform(self, app: App) -> Result<()> {
        let post = Post::query().includes("user").find(app.db()?, self.post_id).await?;
        for reader in User::query().where_not("id", post.user_id).all(app.db()?).await? {
            PostsMailer::new_post(&post, &reader)?.deliver_later().await?;
        }
        Ok(())
    }
}

pub struct PostsMailer;

impl PostsMailer {
    /// app/views/posts_mailer/new_post.html and new_post.text
    pub fn new_post(post: &Post, reader: &User) -> Result<Mail> {
        let mail = Mail::render("posts_mailer/new_post", context! { post, reader })?;
        Ok(mail.to(&reader.email).subject(format!("New: {}", post.title)))
    }
}

const FILES: &[(&str, &str)] = &[
    (
        "config/settings.toml",
        r#"
app_name = "Blog"
time_zone = "Europe/Istanbul"

[mailer]
default_from = "Blog <hello@example.com>"
"#,
    ),
    (
        "config/environments/production.toml",
        r#"
[database]
url = "postgres://localhost/blog"   # DATABASE_URL takes precedence

[jobs]
adapter = "database"                # nothing gets lost when the server restarts

[mailer]
delivery_method = "smtp"
smtp = { host = "smtp.example.com", username = "blog" }   # the password is in the credentials

[security]
allowed_hosts = ["blog.example.com"]
force_ssl = true
"#,
    ),
    (
        "app/views/layouts/application.html",
        "<title>{{ app_name }}</title>\n{{ csrf_meta_tags() }}\n{{ javascript_importmap_tags() }}\n<body>{{ content }}</body>",
    ),
    ("app/javascript/application.js", "import \"@hotwired/turbo-rails\""),
    (
        "app/views/posts/index.html",
        r#"
{{ provide("title", "Posts") }}

<div id="posts">
  {{ render("post", collection=posts) }}
</div>

{{ link_to("New post", new_post_path(), class="button") }}
"#,
    ),
    (
        "app/views/posts/_post.html",
        r#"
<article id="{{ dom_id(post) }}">
  {% if post.cover %}{{ image_tag(post.cover, alt="") }}{% endif %}
  <h2>{{ link_to(post.title, post) }}</h2>
  <p>{{ post.user.name }}, {{ time_ago_in_words(post.published_at) }} ago</p>
</article>
"#,
    ),
    (
        "app/views/posts/_form.html",
        r#"
{% call(f) form_with(model=post) %}
  {{ f.error_messages() }}
  {{ f.label("title") }} {{ f.text_field("title") }}
  {{ f.label("body") }} {{ f.rich_text_area("body") }}
  {{ f.label("cover") }} {{ f.file_field("cover", accept="image/*") }}
  {{ f.submit() }}
{% endcall %}
"#,
    ),
    (
        "app/views/posts/show.html",
        r#"
<h1>{{ post.title }}</h1>
{{ post.body }}

{{ turbo_stream_from(post, "comments") }}
<div id="comments">
  {{ render(post.comments) }}
</div>
"#,
    ),
    ("app/views/posts/new.html", "{{ render('form', post=post) }}"),
    ("app/views/comments/_comment.html", "<p id=\"{{ dom_id(comment) }}\">{{ comment.body }}</p>"),
    ("app/views/posts_mailer/new_post.text", "Hi {{ reader.name }}, {{ post.user.name }} wrote {{ post_url(post) }}"),
    ("tests/fixtures/users.yml", "ada:\n  name: Ada\n  email: ada@example.com\ngrace:\n  name: Grace\n  email: grace@example.com\n"),
    ("tests/fixtures/posts.yml", "draft:\n  title: Hello, World\n  user: ada\n"),
];

/// The application in a directory of its own.
struct Site {
    dir: tempfile::TempDir,
    client: TestClient,
}

impl Deref for Site {
    type Target = TestClient;

    fn deref(&self) -> &TestClient {
        &self.client
    }
}

async fn client() -> Site {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in FILES {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content.trim_start()).unwrap();
    }
    let mut config = Config::test(dir.path()).unwrap();
    config.database.url = "sqlite::memory:".into();
    let application = Application::with_config(config)
        .routes(routes::draw)
        .migrations(vec![Box::new(m20260101000000_create_others::CreateOthers), Box::new(m20260101000001_create_posts::CreatePosts)])
        .job::<NewPostJob>();
    Site { client: TestClient::build(application).await.unwrap(), dir }
}

#[tokio::test]
async fn publishing_a_post() {
    let client = client().await;
    let post: Post = client.fixture("draft").await;
    client.get("/posts").await.assert_ok().assert_not_contains("Hello, World");

    client.post_form("/session", &[("email", "ada@example.com")]).await.assert_redirect();
    client.post_form(&format!("/posts/{}/publish", post.to_param()), &[]).await.assert_redirect();
    client.travel(2.days());
    client.get("/posts").await.assert_select("#posts h2", "Hello, World").assert_select("#posts p", "Ada, 2 days ago");

    while client.app().jobs().perform_enqueued().await.unwrap() > 0 {}
    assert_eq!(client.app().mailer().deliveries()[0].to, ["grace@example.com"]);
}

#[tokio::test]
async fn commenting_live() {
    let client = client().await;
    client.post_form("/session", &[("email", "ada@example.com")]).await.assert_redirect();
    let page = client.browser().await;
    page.visit("/posts/new").await;
    page.fill_in("Title", "Hello").await;
    page.click_on("Create Post").await;
    page.within("h1").assert_text("Hello").await;
    page.assert_selector("turbo-cable-stream-source[connected]").await;

    let post = Post::find_by(client.db(), "title", "Hello").await.unwrap().unwrap();
    client.post_form(&format!("/posts/{}/comments", post.to_param()), &[("comment[body]", "Nice!")]).await;
    page.within("#comments").assert_text("Nice!").await;
}

#[tokio::test]
async fn writing_a_post() {
    let client = client().await;
    client.get("/").await.assert_redirected_to("/posts");
    client.get("/posts/new").await.assert_redirected_to("/session/new");
    client.post_form("/session", &[("email", "ada@example.com")]).await;
    client.get("/posts/new").await.assert_ok().assert_contains("<trix-editor");
    client.post_form("/posts", &[("post[title]", " ")]).await.assert_status(422).assert_contains("Title can&#39;t be blank");

    client.post_form("/posts", &[("post[title]", "Hello"), ("post[body]", "<h1>Hi</h1>")]).await.assert_redirect();
    let post = Post::find_by(client.db(), "title", "Hello").await.unwrap().unwrap();
    let path = format!("/posts/{}", post.to_param());
    client.post_form(&format!("{path}/comments"), &[("comment[body]", "Nice")]).await.assert_redirected_to(&path);
    client.get(&path).await.assert_contains("<h1>Hi</h1>").assert_contains("<p id=\"comment_1\">Nice</p>");

    let (ada, id) = (client.fixture("ada").await, post.id.unwrap());
    queries(client.db(), ada, id, Params::from_value(json!({ "title": "Hello again" }))).await.unwrap();
    assert_eq!(client.app().jobs().enqueued_of::<NewPostJob>().len(), 1);
    assert_eq!(Post::query().order("title").pluck::<String>(client.db(), "title").await.unwrap(), ["Hello again", "Hello, World", "Ideas"]);
}

#[test]
fn settings() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let site = runtime.block_on(client());
    let config = Config::load_from(site.dir.path(), Environment::Production).unwrap();
    assert_eq!((config.app_name.as_str(), config.time_zone, config.security.force_ssl), ("Blog", Tz::Europe__Istanbul, true));
    assert_eq!((config.mailer.smtp.host.as_str(), config.jobs.adapter), ("smtp.example.com", noolara::jobs::Adapter::Database));
}

/// Lines without indentation and comments, which may be in another language.
fn lines(code: &str) -> Vec<&str> {
    let code = code.lines().map(|line| line.split(" // ").next().unwrap().split(" # ").next().unwrap().trim());
    code.filter(|line| !line.is_empty() && !line.starts_with("//")).collect()
}

#[test]
fn what_the_readmes_show() {
    let code = lines(include_str!("readme.rs"));
    for (name, text) in [("README.md", include_str!("../README.md")), ("README.tr.md", include_str!("../README.tr.md"))] {
        let mut count = 0;
        for block in text.split("\n```").skip(1).step_by(2) {
            let (language, block) = block.split_once('\n').unwrap();
            let is_here = match language {
                "rust" => code.windows(lines(block).len()).any(|part| part == lines(block)),
                // The first line says which file it is: `{# app/views/posts/index.html #}`.
                "html" | "toml" => {
                    let (path, block) = block.split_once('\n').unwrap();
                    let path = path.trim_matches(['{', '#', '}', ' ']);
                    FILES.iter().any(|(name, content)| *name == path && lines(content) == lines(block))
                }
                _ => continue,
            };
            assert!(is_here, "{name} shows something else:\n{block}");
            count += 1;
        }
        assert_eq!(count, 16, "{name}");
    }
}
