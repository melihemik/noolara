# noolara

**A Rails-inspired, batteries-included web framework for Rust.**

noolara brings the Ruby on Rails way of building web applications to Rust:
convention over configuration, generators, an ActiveRecord-style ORM with
migrations and validations, RESTful routing, controllers with filters, layouts
and partials, sessions and flash, CSRF protection, i18n, background jobs,
mailers, WebSockets (ActionCable-compatible), file uploads, encrypted
credentials and an integration test client — in one crate.

> Türkçe açıklama için [aşağıya](#türkçe) bakın.

```rust
use noolara::prelude::*;

#[tokio::main]
async fn main() -> noolara::Result<()> {
    Application::new()?
        .routes(|r| {
            r.root(|_c: Context| async { Ok(Response::html("<h1>Hello, noolara!</h1>")) });
        })
        .run() // `cargo run` serves; `cargo run -- routes`, `db:migrate`, ... also work
        .await
}
```

## Getting started

```sh
cargo install --git https://github.com/melihemik/noolara noolara
noolara new blog                 # --database=postgresql | mysql
cd blog
noolara g scaffold Post title:string body:text published:boolean
noolara g authentication
cargo run -- db:prepare
cargo run                        # http://localhost:3000/posts
cargo test
```

A complete generated application lives in [`examples/blog`](examples/blog), and
[`examples/ping_api.rs`](examples/ping_api.rs) is the original noolara ping service
(`/api/ping`, `/api/mongo-ping`, `/ra`, `/test-web/`) rebuilt on the framework:

```sh
cargo run --example ping_api                     # http://127.0.0.1:8080/test-web/
cargo run --example ping_api --features mongodb  # real MongoDB ping
```

## Rails → noolara

| Rails | noolara |
|---|---|
| `rails new`, `rails generate` | `noolara new`, `noolara g model/migration/controller/scaffold/resource/mailer/job/channel/authentication` |
| `config/routes.rb` | `Router`: `resources`, `resource`, `namespace`, `scope`, `member`, `collection`, `root`, `redirect`, constraints, named route helpers |
| ActionController | `Controller` + `Resource` traits, `before_action`/`after_action`/`rescue_from`, `respond_to`, strong params (`require`/`permit`/`expect`), `rate_limit` |
| ActiveRecord | `#[derive(Model)]` with associations (`belongs_to`, `has_many`, `has_one`, many-to-many, polymorphic, through), dependents, counter caches, nested attributes, `Query` builder, eager loading, validations, normalizations, callbacks, dirty tracking, optimistic locking, single table inheritance, transactions, `has_secure_password`, enums (`db_enum!`) |
| Migrations | Reversible `Migration`s with the `Schema` DSL (tables, columns, indexes, foreign keys, checks), `db:migrate`, `db:rollback`, `db:migrate:status` (SQLite, PostgreSQL, MySQL) |
| ActionView | Jinja-style templates (minijinja): layouts, partials, collections, `content_for`/`provide`, `form_with`, `link_to`, `button_to`, asset tags, number/text/date helpers |
| Sessions, flash, cookies | Encrypted cookie session, `flash`/`flash.now`, signed and encrypted cookies |
| Security | CSRF tokens, host authorization, `force_ssl`, HSTS, CSP, parameter filtering, Argon2 passwords |
| I18n | YAML/TOML/JSON locales, interpolation, pluralization, `l()` dates; English and Turkish built in |
| Rails.cache | `Cache` (memory/null) with `fetch`, `increment`, TTLs |
| ActiveJob | `Job` trait; `async`, `inline`, `database` (persistent queue, `jobs:work`) and `test` adapters with retries |
| ActionMailer | `Mail`, templates in `app/views/<mailer>/`, `deliver_now`/`deliver_later`, attachments, previews at `/noolara/mailers`, interceptors; `log`, `test`, `file`, `smtp` or your own delivery |
| ActionCable / Turbo | `Channel`s and `Connection`s speaking the protocol of `@rails/actioncable`, streams, remote disconnects, broadcasts across processes through the database; `turbo_stream_from`, `TurboStream` responses, broadcasts of records and page refreshes |
| ActiveStorage | `HasOneAttached` and `HasManyAttached` fields, validations of files, variants of images, direct uploads, S3, mirrors, services of your own |
| Credentials | `config/credentials.toml.enc` + `config/master.key`, `credentials:edit` |
| Integration tests | `noolara::testing::TestClient` with a cookie jar and assertions |

## A tour

### Models and migrations

```rust
use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Post {
    pub id: Id,
    #[validates(presence, length(max = 120), uniqueness(case_sensitive = false))]
    #[normalizes(squish)]
    pub title: String,
    pub body: String,
    pub published: bool,
    pub user_id: i64,
    #[belongs_to(counter_cache, touch)]
    pub user: BelongsTo<User>,
    #[has_many(dependent = "destroy")]
    pub comments: HasMany<Comment>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Post {
    async fn after_create_commit(&self, _db: &Db) -> noolara::Result<()> {
        log::info!("{} was published", self.title);
        Ok(())
    }
}

pub struct CreatePosts;

impl Migration for CreatePosts {
    fn version(&self) -> &'static str { "20260101120000" }
    fn name(&self) -> &'static str { "CreatePosts" }
    fn change(&self, s: &mut Schema) {
        s.create_table("posts", |t| {
            t.string("title").not_null().unique();
            t.text("body");
            t.boolean("published").not_null().default(false);
            t.references("user").not_null().foreign_key("users");
            t.timestamps();
        });
    }
}
```

```rust
let recent = Post::query()
    .where_eq("published", true)
    .where_contains("title", "rust")
    .includes("user, comments")
    .order_desc("created_at")
    .paginate(db, 1, 20)
    .await?;
let mut post = Post::find(db, 1).await?;
post.update(db, &params).await?;                    // validations + callbacks
let latest = post.comments().order_desc("id").limit(5).all(db).await?;
let author = post.user(db).await?;
let per_user: Vec<(i64, i64)> = Post::query().count_by(db, "user_id").await?;
db.transaction(|tx| async move { /* ... */ Ok(()) }).await?;
```

### Routes and controllers

```rust
r.root(pages::home);
r.resources::<PostsController>("posts").nested(|r| {
    r.resources::<CommentsController>("comments").only(&["create", "destroy"]);
    r.member(|r| { r.post("/publish", PostsController::publish); });
});
r.namespace("admin", |r| { r.resources::<admin::UsersController>("users"); });
r.health_check("/up");
```

```rust
pub struct PostsController;

impl Controller for PostsController {
    async fn before_action(c: &mut Context) -> noolara::Result<()> {
        if c.action_in(&["create", "update", "destroy"]) && c.session_get::<i64>("user_id").is_none() {
            return Err(Error::halt(Response::redirect("/session/new").alert("Please sign in.")));
        }
        Ok(())
    }
}

impl Resource for PostsController {
    async fn index(c: Context) -> noolara::Result<Response> {
        let posts = Post::query().order_desc("id").all(c.db()?).await?;
        c.respond_to()
            .html(|| c.render("posts/index", context! { posts => &posts }))
            .json(|| c.json(&posts))
            .finish()
    }

    async fn create(c: Context) -> noolara::Result<Response> {
        let mut post = Post::new_from(&c.params().expect("post", &["title", "body"])?)?;
        match post.save(c.db()?).await {
            Ok(()) => Ok(c.redirect_to(c.path_for("post", &[&post.to_param()])?).notice("Post was created.")),
            Err(Error::RecordInvalid(errors)) => {
                c.render_status(422, "posts/new", context! { post, errors => errors.to_json() })
            }
            Err(e) => Err(e),
        }
    }
}
```

### Views

`app/views/layouts/application.html`

```html
<!DOCTYPE html>
<html>
  <head>
    <title>{{ content_for('title') or 'Blog' }}</title>
    {{ csrf_meta_tags() }}
    {{ stylesheet_link_tag('application') }}
  </head>
  <body>
    {% if notice %}<p class="notice">{{ notice }}</p>{% endif %}
    {{ content }}
  </body>
</html>
```

`app/views/posts/index.html` and `app/views/posts/_form.html`

```html
{{ provide('title', 'Posts') }}
{{ render('post', collection=posts) }}
{{ link_to('New post', new_post_path(), class='button') }}

{% set f = form_with(model=post, scope='post', url=posts_path(), errors=errors) %}
{{ f.start() }}
  {{ f.error_messages() }}
  {{ f.label('title') }} {{ f.text_field('title') }}
  {{ f.text_area('body', rows=5) }}
  {{ f.submit() }}
{{ f.end() }}
```

Helpers include `link_to`, `button_to`, `mail_to`, `image_tag`, `asset_path`,
`javascript_include_tag`, `t`, `l`, `time_ago_in_words`, `number_to_currency`,
`number_to_human_size`, `pluralize`, `simple_format`, `dom_id`, `cycle`, `debug`,
`turbo_stream_from`, and filters such as `truncate`, `humanize`, `titleize`,
`parameterize`, `strftime`, `time_ago`.

### Jobs, mailers, cable and storage

```rust
#[derive(Serialize, Deserialize)]
struct WelcomeJob { user_id: i64 }

impl Job for WelcomeJob {
    async fn perform(self, _app: App) -> noolara::Result<()> {
        // app/views/user_mailer/welcome.html and app/views/user_mailer/welcome.text
        let mail = Mail::render("user_mailer/welcome", context! { id => self.user_id })?;
        mail.to("ada@example.com").subject("Welcome!").deliver_now().await
    }
}

WelcomeJob { user_id: 1 }.perform_later().await?;
post.cover.attach(c.file("post[cover]").unwrap());        // a field `cover: HasOneAttached`
```

Pages with `{{ turbo_stream_from(post, 'comments') }}` change by themselves:

```rust
impl Model for Comment {
    async fn after_commit(&self, _db: &Db) -> noolara::Result<()> {
        // Appends, replaces or removes app/views/comments/_comment.html
        self.broadcast_to((Post::dom_id_for(self.post_id), "comments")).changes().await
    }
}
```

For everything else there are channels, for the scripts of `@rails/actioncable`:

```rust
#[derive(Default)]
struct ChatChannel;

impl Channel for ChatChannel {
    async fn subscribed(&mut self, sub: &Subscription) -> noolara::Result<()> {
        let room = Room::find(sub.db()?, sub.params().id()?).await?;
        sub.stream_for(&room);
        Ok(())
    }

    async fn perform(&mut self, sub: &Subscription, action: &str, data: Params) -> noolara::Result<()> {
        match action {
            "speak" => {
                Message::create(sub.db()?, Message::new_from(&data.permit(&["text"]))?).await?;
                Ok(())
            }
            _ => Err(Error::ActionNotFound(action.into())),
        }
    }
}

Application::new()?.channel::<ChatChannel>().cable_connection::<Visitor>();
ChatChannel::broadcast_to(&room, &message).await?; // from anywhere: an action, a job, a hook
```

### Testing

```rust
#[tokio::test]
async fn creating_a_post() {
    let config = Config::test(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let client = TestClient::build(blog::application_with(config)).await.unwrap();
    let res = client.post_form("/posts", &[("post[title]", "Hello")]).await.assert_redirect();
    client.follow_redirect(&res).await.assert_ok().assert_contains("Hello");
}
```

## Configuration

Settings are layered: built-in environment defaults → `config/settings.toml` →
`config/environments/<env>.toml` → the credentials → environment variables (`DATABASE_URL`,
`SECRET_KEY_BASE`, `HOST`, `PORT`, `WEB_CONCURRENCY`, and for any other setting its path:
`NOOLARA__MAILER__SMTP__PASSWORD`). The environment comes from
`NOOLARA_ENV` (`development`, `test`, `production`). Secrets belong in encrypted
credentials (`cargo run -- credentials:edit`), which `config/master.key` or
`NOOLARA_MASTER_KEY` unlocks. There, `[mailer.smtp] password = "..."` is the setting of that
name.

```toml
app_name = "Blog"

[server]
host = "127.0.0.1"
port = 3000

[database]
url = "sqlite://db/development.sqlite3"   # postgres://... or mysql://...

[security]
allowed_hosts = ["blog.example.com"]
force_ssl = true

[jobs]
adapter = "database"

[cable]
adapter = "database"                      # reach the pages of all processes
```

Cargo features: `sqlite` (default), `postgres`, `mysql`, `smtp` (SMTP delivery via
lettre), `s3` (files in Amazon S3 or something like it), `images` (variants of attached
images) and `mongodb` (`noolara::mongo`).

## Application commands

`cargo run -- <command>` inside an app (or `noolara <command>`):
`server` (`-p`, `-b`), `routes` (`-g`), `db:create`, `db:drop`, `db:migrate`
(`VERSION=`), `db:rollback` (`STEP=`), `db:migrate:status`, `db:seed`, `db:setup`,
`db:prepare`, `db:reset`, `jobs:work`, `jobs:stats`, `jobs:retry`,
`credentials:show`, `credentials:edit`, `secret`, `generate`, `about`.

## Development

```sh
cargo test                     # framework tests
cargo test --all-features      # with all of them compiled in
cd examples/blog && cargo test # the example application
```

---

## Türkçe

**noolara, Ruby on Rails'ten ilham alan, "her şey dahil" bir Rust web çatısıdır.**

Rails'teki alışkanlıklarla Rust'ta uygulama geliştirmenizi sağlar: yapılandırma
yerine gelenek, kod üreticiler, göç (migration) ve doğrulamalı ActiveRecord tarzı
ORM, RESTful yönlendirme, filtreli controller'lar, layout ve partial'lar, oturum ve
flash mesajları, CSRF koruması, çoklu dil (Türkçe hazır gelir), arka plan işleri,
e-posta, ActionCable uyumlu WebSocket'ler, dosya yükleme, şifreli kimlik bilgileri
ve entegrasyon test istemcisi.

### Hızlı başlangıç

```sh
cargo install --git https://github.com/melihemik/noolara noolara
noolara new blog
cd blog
noolara g scaffold Yazi baslik:string icerik:text
noolara g authentication
cargo run -- db:prepare
cargo run            # http://localhost:3000
```

### Neler var?

- **Yönlendirme:** `resources`, `namespace`, `member`/`collection`, isimli rota
  yardımcıları (`post_path(post)`), `cargo run -- routes`.
- **Controller:** `before_action`, `after_action`, `rescue_from`, `respond_to`,
  güçlü parametreler (`require`, `permit`, `expect`), `rate_limit`.
- **ORM:** `#[derive(Model)]`, sorgu oluşturucu, doğrulamalar (`presence`,
  `length`, `uniqueness`, `email`, `confirmation` ...), callback'ler, ilişkiler,
  sayfalama, transaction, `has_secure_password`; SQLite, PostgreSQL ve MySQL.
- **Görünümler:** layout, partial, `content_for`, `form_with`, `link_to`,
  `button_to`, sayı/tarih yardımcıları, Turbo Stream.
- **Güvenlik:** şifreli oturum çerezi, CSRF, host doğrulama, HSTS, CSP,
  parametre filtreleme, Argon2 parola özeti.
- **Servisler:** önbellek, arka plan işleri (`async`, `inline`, `database`,
  `test`), e-posta (`log`, `test`, `file`, `smtp`), WebSocket kanalları, disk
  tabanlı dosya depolama, şifreli `credentials`.
- **Test:** `TestClient` ile çerezli istekler ve `assert_*` kontrolleri.

Yapılandırma `config/settings.toml` ve `config/environments/<ortam>.toml`
dosyalarından okunur; ortam `NOOLARA_ENV` ile seçilir. Örnek uygulama için
[`examples/blog`](examples/blog), eski ping servisi için
[`examples/ping_api.rs`](examples/ping_api.rs) dosyasına bakın.

## License

MIT
