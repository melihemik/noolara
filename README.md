# noolara

[![CI](https://github.com/melihemik/noolara/actions/workflows/ci.yml/badge.svg)](https://github.com/melihemik/noolara/actions/workflows/ci.yml)
· [Türkçe](README.tr.md)

noolara is a web framework for Rust that does what Ruby on Rails does, and does it the way Rails
does: routes, controllers, models with migrations, templates and forms, background jobs, mails,
live updates, files, texts with formatting, a cache, tests, and generators that write the first
version of your code. It is a single crate. Turbo, Stimulus and the other scripts that pages need
are part of it, so there is nothing to install or to build for JavaScript.

```rust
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
```

[Getting started](#getting-started) ·
[What there is](#what-there-is) ·
[A tour](#a-tour) ·
[Settings](#settings) ·
[Commands](#commands) ·
[Production](#production) ·
[Changes](CHANGELOG.md)

## Getting started

It takes [Rust](https://rustup.rs) 1.89 or later.

```sh
cargo install --git https://github.com/melihemik/noolara noolara

noolara new blog                # uses SQLite, unless you add --database=postgresql or mysql
cd blog
noolara generate scaffold Post title:string! body:rich_text cover:attachment
noolara generate authentication
noolara db:prepare
noolara dev                     # http://localhost:3000/posts
```

Now there are pages where people sign up, and write posts with pictures in them. When you change the
code, `noolara dev` builds the program again and starts the new one. `noolara test` runs the tests that
came with it, and `noolara routes` lists all addresses.

The documentation of the code has a guide for each part of the framework. To read it, run this in
the application:

```sh
cargo doc --package noolara --no-deps --open
```

[`examples/blog`](examples/blog) is an application that uses most of what there is, and its README
tells where to find what.

## What there is

| Rails | noolara | Guide |
|---|---|---|
| Routes | `resources`, `resource`, `namespace`, `scope`, nested and shallow ones, constraints, subdomains, redirects, a path helper for each | `routing` |
| Action Controller | `before_action`, `around_action`, `after_action`, `rescue_from`, strong parameters, sessions, flash, cookies, `respond_to`, ETags, streams, server-sent events, `rate_limit`, `allow_browser`, HTTP authentication | `controller` |
| Active Record | Associations of all kinds, also with one of several models (`delegated_type`), queries, validations, callbacks, dirty tracking, enums, lists and ranges in columns, normalization, encryption, single table inheritance, optimistic and pessimistic locks, nested attributes, counter caches, signed ids, keys of several columns, read replicas, several databases | `record` |
| Migrations, `db/schema.rb` | The same ones for SQLite, PostgreSQL and MySQL, which can be undone without extra code; PostgreSQL's own types, extensions and constraints; `src/db/schema.rs` has the result, and makes new databases | `record::migration` |
| Action View | Layouts, partials, collections, `form_with`, helpers for links, assets, numbers, dates and texts, cached fragments, variants, templates in several languages | `view` |
| Hotwire, import maps | Turbo with frames and streams, Stimulus, `importmap` without a bundler, files for an installable app (PWA) | `view` |
| Active Job, Solid Queue | Queues, priorities, retries, jobs for later, recurring jobs, limits on what runs at the same time, long jobs that go on where they stopped, callbacks | `jobs` |
| Action Mailer | Templates in HTML and text, attachments, previews, interceptors, SMTP | `mailer` |
| Action Mailbox | Rules for incoming mails, from Postmark, SendGrid, Mailgun, Mandrill or your own mail server | `mailbox` |
| Action Cable, Solid Cable | Channels, and pages that change by themselves, also across several servers | `cable` |
| Active Storage | Files of records on disk or in S3, mirrors, smaller versions of images, previews of PDFs and videos, direct uploads | `storage` |
| Action Text | Texts with formatting, pictures, files and mentions, written in the editor Trix | `rich_text` |
| `Rails.cache`, Solid Cache | In memory, in files or in the database, with `fetch` and expiry | `cache` |
| Engines | Parts of an application from other crates, with their routes, models, migrations, templates, styles, scripts, translations and jobs | `app::engine` |
| Active Support | Inflections, durations, time zones, current attributes, events (`ActiveSupport::Notifications`), an error reporter | `support`, `monitoring` |
| I18n | Translations, plurals, dates and numbers of a language; English and Turkish are built in | `i18n` |
| Security | Protection against forged requests, content security policy, allowed hosts, signed and encrypted messages, passwords with Argon2 | `security` |
| Credentials | Encrypted settings, one file for each environment | `config` |
| Tests | A client that behaves like a browser, system tests in a real one, fixtures, time travel, a clean database for each test | `testing` |
| `rails new`, `rails generate` | Generators for applications, engines, scaffolds, authentication and [more](#commands) | `generators` |

If you know Rails, this is different:

- The code has to be compiled. `noolara dev` does that whenever a file has changed: requests wait for
  the new program meanwhile, and the browser shows what the compiler doesn't like. Templates, styles,
  scripts and translations are read again for every request in development.
- Associations are never loaded behind your back. A page that uses one says which `includes` is
  missing in the query, so there is no "N+1".
- Templates are written in the language of [Jinja](https://docs.rs/minijinja).
- There is no console, since Rust has none. `noolara dbconsole` opens the database, and
  `noolara generate task` writes commands of your own.

## A tour

All of this belongs to one application. It's compiled and tested with noolara, see
[`tests/readme.rs`](tests/readme.rs).

### Models

```rust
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
```

A migration makes the table. Going back is up to noolara: it knows how to undo this.

```rust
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
```

Queries are put together step by step, and run when you ask for records:

```rust
let page = Post::published().where_contains("title", "rust").includes("user, cover").paginate(db, 1, 20).await?;
let post = ada.posts().create(db, Post { title: "Ideas".into(), ..Default::default() }).await?;
let comments = post.comments().where_gt("created_at", 1.week().ago()).order_desc("id").limit(5).all(db).await?;
let by_author: Vec<(i64, i64)> = Post::published().count_by(db, "user_id").await?;

db.transaction(|db| async move {
    let mut post = Post::query().lock().find(&db, id).await?;
    post.update(&db, &params).await?; // with validations and callbacks
    NewPostJob { post_id: id }.perform_later().await // once all of this is saved
})
.await?;
```

### Routes and controllers

```rust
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
```

```rust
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
```

### Views

```html
{# app/views/posts/index.html #}
{{ provide("title", "Posts") }}

<div id="posts">
  {{ render("post", collection=posts) }}
</div>

{{ link_to("New post", new_post_path(), class="button") }}
```

```html
{# app/views/posts/_post.html #}
<article id="{{ dom_id(post) }}">
  {% if post.cover %}{{ image_tag(post.cover, alt="") }}{% endif %}
  <h2>{{ link_to(post.title, post) }}</h2>
  <p>{{ post.user.name }}, {{ time_ago_in_words(post.published_at) }} ago</p>
</article>
```

```html
{# app/views/posts/_form.html #}
{% call(f) form_with(model=post) %}
  {{ f.error_messages() }}
  {{ f.label("title") }} {{ f.text_field("title") }}
  {{ f.label("body") }} {{ f.rich_text_area("body") }}
  {{ f.label("cover") }} {{ f.file_field("cover", accept="image/*") }}
  {{ f.submit() }}
{% endcall %}
```

### Jobs and mails

```rust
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
```

```rust
impl PostsMailer {
    /// app/views/posts_mailer/new_post.html and new_post.text
    pub fn new_post(post: &Post, reader: &User) -> Result<Mail> {
        let mail = Mail::render("posts_mailer/new_post", context! { post, reader })?;
        Ok(mail.to(&reader.email).subject(format!("New: {}", post.title)))
    }
}
```

### Live updates

A page that listens to a stream changes as soon as somebody writes a comment, without a line of
JavaScript:

```html
{# app/views/posts/show.html #}
<h1>{{ post.title }}</h1>
{{ post.body }}

{{ turbo_stream_from(post, "comments") }}
<div id="comments">
  {{ render(post.comments) }}
</div>
```

```rust
impl Model for Comment {
    async fn after_commit(&self, _db: &Db) -> Result<()> {
        // Appends, replaces or removes app/views/comments/_comment.html
        self.broadcast_to((Post::dom_id_for(self.post_id), "comments")).changes().await
    }
}
```

### Tests

```rust
#[tokio::test]
async fn publishing_a_post() {
    let client = client().await;
    let post: Post = client.fixture("draft").await; // from tests/fixtures/posts.yml
    client.get("/posts").await.assert_ok().assert_not_contains("Hello, World");

    client.post_form("/session", &[("email", "ada@example.com")]).await.assert_redirect();
    client.post_form(&format!("/posts/{}/publish", post.to_param()), &[]).await.assert_redirect();
    client.travel(2.days());
    client.get("/posts").await.assert_select("#posts h2", "Hello, World").assert_select("#posts p", "Ada, 2 days ago");

    while client.app().jobs().perform_enqueued().await.unwrap() > 0 {} // jobs can bring more jobs
    assert_eq!(client.app().mailer().deliveries()[0].to, ["grace@example.com"]);
}
```

System tests use the application in Chrome, as people do:

```rust
#[tokio::test]
async fn commenting_live() {
    let client = client().await;
    client.post_form("/session", &[("email", "ada@example.com")]).await.assert_redirect();
    let page = client.browser().await; // it's signed in, too
    page.visit("/posts/new").await;
    page.fill_in("Title", "Hello").await;
    page.click_on("Create Post").await;
    page.within("h1").assert_text("Hello").await; // waits until it's there
    page.assert_selector("turbo-cable-stream-source[connected]").await;

    let post = Post::find_by(client.db(), "title", "Hello").await.unwrap().unwrap();
    client.post_form(&format!("/posts/{}/comments", post.to_param()), &[("comment[body]", "Nice!")]).await;
    page.within("#comments").assert_text("Nice!").await; // without loading the page again
}
```

## Settings

They are in `config/settings.toml`, and what is only for one environment is in
`config/environments`:

```toml
# config/environments/production.toml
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
```

- `NOOLARA_ENV` is the environment: `development`, `test` or `production`.
- Passwords and keys belong in the credentials, an encrypted file that can be committed.
  `noolara credentials:edit` opens it. `config/master.key` or `NOOLARA_MASTER_KEY` has the key, and
  is not for others.
- An environment variable takes precedence over all files. `NOOLARA__MAILER__SMTP__PASSWORD` is
  `password` in the section `[mailer.smtp]`; `DATABASE_URL`, `SECRET_KEY_BASE`, `HOST` and `PORT` are
  shorter names for the most important ones.

The features of the crate are chosen in `Cargo.toml`:

| Feature | |
|---|---|
| `sqlite`, `postgres`, `mysql` | the databases; only `sqlite` is on by default |
| `smtp` | sending mails |
| `images` | other versions of images: smaller, cropped, in another format |
| `s3` | files in Amazon S3, or in something that works like it |
| `mongodb` | a connection to MongoDB, without models |

## Commands

`noolara COMMAND` works anywhere in an application, and is short for `cargo run -- COMMAND`.
`noolara help` lists all commands, and `noolara help COMMAND` tells more about one.

| | |
|---|---|
| Application | `server` `dev` `routes` `about` `generate` `destroy` `stats` `notes` `time:zones` `cache:clear` `tmp:clear` `help` |
| Database | `db:prepare` `db:migrate` `db:migrate:status` `db:migrate:up` `db:migrate:down` `db:migrate:redo` `db:migrate:reset` `db:rollback` `db:forward` `db:schema:dump` `db:schema:load` `db:version` `db:abort_if_pending_migrations` `db:create` `db:drop` `db:setup` `db:reset` `db:seed` `db:seed:replant` `db:truncate_all` `db:fixtures:load` `db:encryption:init` `dbconsole` |
| Jobs, mails, files | `jobs:work` `jobs:stats` `jobs:failed` `jobs:retry` `jobs:discard` `jobs:clear` `mailbox:receive` `storage:purge_unattached` |
| Secrets | `credentials:edit` `credentials:show` `credentials:fetch` `secret` |
| Generators | `scaffold` `scaffold_controller` `resource` `model` `migration` `controller` `authentication` `rich_text` `mailer` `mailbox` `job` `channel` `stimulus` `task` `integration_test` `system_test` |

## Production

`cargo build --release` puts everything into one file: the code, the templates, styles, scripts and
translations, the settings, and what is in `public`. Copy `target/release/blog` to a server, and start
it there:

```sh
export SECRET_KEY_BASE=...    # ./blog secret makes one up
./blog db:prepare             # creates the database or brings it up to date
./blog                        # listens at port 3000, in the environment production
```

A file next to the program, such as `config/settings.toml`, takes the place of the one in it. Keys are
never in there. `noolara new` also writes a workflow for GitHub Actions and a `Dockerfile`:

```sh
docker build -t blog .
docker run -d -p 80:3000 -e SECRET_KEY_BASE=... -v blog_storage:/app/storage blog
```

The server does the jobs as well, and jobs, live updates and the cache go through the database, so
there is nothing else to run. That's also true for several servers, as long as they share the files,
for example in S3. `GET /up` tells load balancers that all is well.

## Working on noolara

```sh
cargo test --workspace --all-features               # with SQLite; only Chrome has to be installed
cargo test --test generated -- --ignored            # makes applications with the generators, and tests them
cargo clippy --workspace --all-features --all-targets
cd examples/blog && cargo test && cargo test --test system
```

`TEST_DATABASE_URL=postgres://user:password@localhost` runs the tests on PostgreSQL, or on MySQL with
`mysql://`. They create databases of their own there. `TEST_S3_URL=http://key:secret@localhost:9000/bucket`
adds those with a real S3 service. The [workflow](.github/workflows/ci.yml) does all of it for every
push.

[`examples/ping_api.rs`](examples/ping_api.rs) is what noolara was in the beginning: a small service
that answers pings.

## License

MIT. The scripts of others that are part of noolara are listed in
[`src/assets/LICENSES.md`](src/assets/LICENSES.md).
