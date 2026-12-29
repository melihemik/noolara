# noolara

[![CI](https://github.com/melihemik/noolara/actions/workflows/ci.yml/badge.svg)](https://github.com/melihemik/noolara/actions/workflows/ci.yml)
· [English](README.md)

noolara, Ruby on Rails'in yaptıklarını Rust'ta, Rails'in yaptığı biçimde yapan bir web çatısıdır:
rotalar, controller'lar, migration'lı modeller, şablonlar ve formlar, arka plan işleri, e-postalar,
canlı güncellemeler, dosyalar, biçimli metinler, önbellek, testler ve kodunuzun ilk halini yazan
üreticiler. Hepsi tek bir crate'tir. Sayfaların gereksindiği Turbo, Stimulus ve öteki betikler de
onunla birlikte gelir; JavaScript için kurulacak ya da derlenecek bir şey yoktur.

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

[Başlarken](#başlarken) ·
[Neler var](#neler-var) ·
[Kısa bir tur](#kısa-bir-tur) ·
[Ayarlar](#ayarlar) ·
[Komutlar](#komutlar) ·
[Yayına alma](#yayına-alma) ·
[Değişiklikler (İngilizce)](CHANGELOG.md)

## Başlarken

[Rust](https://rustup.rs) 1.89 ya da daha yenisi gerekir.

```sh
cargo install --git https://github.com/melihemik/noolara noolara

noolara new blog                # SQLite kullanır; --database=postgresql ya da mysql de olur
cd blog
noolara generate scaffold Post title:string! body:rich_text cover:attachment
noolara generate authentication
noolara db:prepare
noolara dev                     # http://localhost:3000/posts
```

Artık insanların kaydolup resimli yazılar yazabildiği sayfalar var. Kodu değiştirdiğinizde
`noolara dev` programı yeniden derleyip yenisini başlatır. `noolara test` bunlarla birlikte gelen
testleri çalıştırır, `noolara routes` bütün adresleri listeler.

Kodun belgelerinde çatının her bölümü için bir kılavuz bulunur (İngilizce). Okumak için uygulamanın
içinde şunu çalıştırın:

```sh
cargo doc --package noolara --no-deps --open
```

[`examples/blog`](examples/blog) buradakilerin çoğunu kullanan bir uygulamadır; neyi nerede
bulacağınızı kendi README'si anlatır.

## Neler var

| Rails | noolara | Kılavuz |
|---|---|---|
| Routes | `resources`, `resource`, `namespace`, `scope`, iç içe ve kısaltılmış rotalar, kısıtlar, alt alan adları, yönlendirmeler, her rota için bir yol fonksiyonu | `routing` |
| Action Controller | `before_action`, `around_action`, `after_action`, `rescue_from`, güçlü parametreler, oturumlar, flash, çerezler, `respond_to`, ETag'ler, akışlar, sunucudan gelen olaylar (SSE), `rate_limit`, `allow_browser`, HTTP kimlik doğrulaması | `controller` |
| Active Record | Birkaç modelden birine giden (`delegated_type`) dahil her türden ilişki, sorgular, doğrulamalar, geri çağrılar, değişiklik takibi, enum'lar, sütunlarda listeler ve aralıklar, normalleştirme, şifreleme, tek tabloda kalıtım, iyimser ve kötümser kilitler, iç içe kayıtlar, sayaçlar, imzalı kimlikler, birkaç sütunlu anahtarlar, okuma kopyaları, birden çok veritabanı | `record` |
| Migrations, `db/schema.rb` | SQLite, PostgreSQL ve MySQL için aynı migration'lar; geri almak için ayrıca kod yazılmaz. PostgreSQL'in kendi türleri, eklentileri ve kısıtları da kullanılabilir. Sonuç `src/db/schema.rs` dosyasındadır, yeni veritabanları ondan kurulur | `record::migration` |
| Action View | Yerleşimler, parçalar, koleksiyonlar, `form_with`; bağlantı, dosya, sayı, tarih ve metin yardımcıları; önbelleğe alınan parçalar, varyantlar, dile göre şablonlar | `view` |
| Hotwire, import maps | Frame'leri ve stream'leriyle Turbo, Stimulus, paketleyici istemeyen `importmap`, kurulabilir uygulama (PWA) dosyaları | `view` |
| Active Job, Solid Queue | Kuyruklar, öncelikler, yeniden denemeler, ileri tarihli ve yinelenen işler, aynı anda çalışanlara sınır, kaldığı yerden süren uzun işler, geri çağrılar | `jobs` |
| Action Mailer | HTML ve metin şablonları, ekler, önizlemeler, araya giren kodlar, SMTP | `mailer` |
| Action Mailbox | Gelen e-postalar için kurallar; Postmark, SendGrid, Mailgun, Mandrill ya da kendi e-posta sunucunuzdan | `mailbox` |
| Action Cable, Solid Cable | Kanallar ve kendiliğinden değişen sayfalar; birden çok sunucu arasında da | `cable` |
| Active Storage | Kayıtların diskteki ya da S3'teki dosyaları, yansılar, resimlerin küçük halleri, PDF ve video önizlemeleri, doğrudan yükleme | `storage` |
| Action Text | Trix düzenleyicisiyle yazılan biçimli metinler; içlerinde resimler, dosyalar ve kayıtlar | `rich_text` |
| `Rails.cache`, Solid Cache | Bellekte, dosyalarda ya da veritabanında; `fetch` ve son kullanma süresiyle | `cache` |
| Engine'ler | Uygulamanın başka crate'lerden gelen bölümleri; rotaları, modelleri, migration'ları, şablonları, stilleri, betikleri, çevirileri ve işleriyle | `app::engine` |
| Active Support | Çekimler, süreler, saat dilimleri, isteğe özel değerler, olaylar (`ActiveSupport::Notifications`), hata bildirimi | `support`, `monitoring` |
| I18n | Çeviriler, çoğullar, dile göre tarih ve sayılar; Türkçe ve İngilizce hazır gelir | `i18n` |
| Güvenlik | Sahte isteklere karşı koruma (CSRF), içerik güvenliği politikası, izinli alan adları, imzalı ve şifreli iletiler, Argon2 ile parolalar | `security` |
| Credentials | Her ortam için ayrı dosyada şifreli ayarlar | `config` |
| Testler | Tarayıcı gibi davranan bir istemci, gerçek tarayıcıda sistem testleri, fixture'lar, zamanda yolculuk, her test için temiz bir veritabanı | `testing` |
| `rails new`, `rails generate` | Uygulama, engine, scaffold, kimlik doğrulama ve [daha fazlası](#komutlar) için üreticiler | `generators` |

Rails'i biliyorsanız, şunlar farklıdır:

- Kod derlenir. Bir dosya değiştiğinde bunu `noolara dev` kendiliğinden yapar: istekler o sırada yeni
  programı bekler, derleyicinin bulduğu hataları tarayıcı gösterir. Şablonlar, stiller, betikler ve
  çeviriler ise geliştirme ortamında her istekte yeniden okunur.
- İlişkiler sizden habersiz yüklenmez. Bir ilişkiyi kullanan sayfa, sorguda hangi `includes`'in
  eksik olduğunu söyler; böylece "N+1" oluşmaz.
- Şablonlar [Jinja](https://docs.rs/minijinja) diliyle yazılır.
- Rust'ta bulunmadığı için konsol yoktur. `noolara dbconsole` veritabanını açar,
  `noolara generate task` size özel komutlar yazar.

## Kısa bir tur

Buradaki her şey tek bir uygulamanın parçasıdır ve noolara ile birlikte derlenip test edilir:
[`tests/readme.rs`](tests/readme.rs).

### Modeller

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

Tabloyu bir migration oluşturur. Geri almak noolara'nın işidir: bunun nasıl geri alınacağını bilir.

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

Sorgular adım adım kurulur ve kayıtları istediğinizde çalışır:

```rust
let page = Post::published().where_contains("title", "rust").includes("user, cover").paginate(db, 1, 20).await?;
let post = ada.posts().create(db, Post { title: "Ideas".into(), ..Default::default() }).await?;
let comments = post.comments().where_gt("created_at", 1.week().ago()).order_desc("id").limit(5).all(db).await?;
let by_author: Vec<(i64, i64)> = Post::published().count_by(db, "user_id").await?;

db.transaction(|db| async move {
    let mut post = Post::query().lock().find(&db, id).await?;
    post.update(&db, &params).await?; // doğrulamaları ve geri çağrılarıyla
    NewPostJob { post_id: id }.perform_later().await // bunların hepsi kaydedildikten sonra
})
.await?;
```

### Rotalar ve controller'lar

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

### Görünümler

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

### İşler ve e-postalar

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
    /// app/views/posts_mailer/new_post.html ve new_post.text
    pub fn new_post(post: &Post, reader: &User) -> Result<Mail> {
        let mail = Mail::render("posts_mailer/new_post", context! { post, reader })?;
        Ok(mail.to(&reader.email).subject(format!("New: {}", post.title)))
    }
}
```

### Canlı güncellemeler

Bir akışı dinleyen sayfa, biri yorum yazar yazmaz değişir; bunun için tek satır JavaScript gerekmez:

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
        // app/views/comments/_comment.html dosyasını ekler, yeniler ya da sayfadan siler
        self.broadcast_to((Post::dom_id_for(self.post_id), "comments")).changes().await
    }
}
```

### Testler

```rust
#[tokio::test]
async fn publishing_a_post() {
    let client = client().await;
    let post: Post = client.fixture("draft").await; // tests/fixtures/posts.yml dosyasından
    client.get("/posts").await.assert_ok().assert_not_contains("Hello, World");

    client.post_form("/session", &[("email", "ada@example.com")]).await.assert_redirect();
    client.post_form(&format!("/posts/{}/publish", post.to_param()), &[]).await.assert_redirect();
    client.travel(2.days());
    client.get("/posts").await.assert_select("#posts h2", "Hello, World").assert_select("#posts p", "Ada, 2 days ago");

    while client.app().jobs().perform_enqueued().await.unwrap() > 0 {} // işler yeni işler doğurabilir
    assert_eq!(client.app().mailer().deliveries()[0].to, ["grace@example.com"]);
}
```

Sistem testleri uygulamayı insanların yaptığı gibi Chrome'da kullanır:

```rust
#[tokio::test]
async fn commenting_live() {
    let client = client().await;
    client.post_form("/session", &[("email", "ada@example.com")]).await.assert_redirect();
    let page = client.browser().await; // tarayıcının da oturumu açıktır
    page.visit("/posts/new").await;
    page.fill_in("Title", "Hello").await;
    page.click_on("Create Post").await;
    page.within("h1").assert_text("Hello").await; // görünene kadar bekler
    page.assert_selector("turbo-cable-stream-source[connected]").await;

    let post = Post::find_by(client.db(), "title", "Hello").await.unwrap().unwrap();
    client.post_form(&format!("/posts/{}/comments", post.to_param()), &[("comment[body]", "Nice!")]).await;
    page.within("#comments").assert_text("Nice!").await; // sayfa yeniden yüklenmeden
}
```

## Ayarlar

Ayarlar `config/settings.toml` dosyasında, yalnızca bir ortama özgü olanlar `config/environments`
dizinindedir:

```toml
# config/environments/production.toml
[database]
url = "postgres://localhost/blog"   # DATABASE_URL varsa o geçerlidir

[jobs]
adapter = "database"                # sunucu yeniden başlayınca hiçbir iş kaybolmaz

[mailer]
delivery_method = "smtp"
smtp = { host = "smtp.example.com", username = "blog" }   # parola credentials dosyasında

[security]
allowed_hosts = ["blog.example.com"]
force_ssl = true
```

- Ortamı `NOOLARA_ENV` belirler: `development`, `test` ya da `production`.
- Parolaların ve anahtarların yeri credentials dosyasıdır; şifreli olduğu için depoya eklenebilir.
  `noolara credentials:edit` onu açar. Anahtarı `config/master.key` dosyasında ya da
  `NOOLARA_MASTER_KEY` değişkenindedir ve kimseyle paylaşılmaz.
- Ortam değişkenleri bütün dosyalardan önce gelir. `NOOLARA__MAILER__SMTP__PASSWORD`,
  `[mailer.smtp]` bölümündeki `password` ayarıdır; `DATABASE_URL`, `SECRET_KEY_BASE`, `HOST` ve `PORT`
  en önemlilerinin kısa adlarıdır.

Crate'in özellikleri `Cargo.toml` içinde seçilir:

| Özellik | |
|---|---|
| `sqlite`, `postgres`, `mysql` | veritabanları; yalnızca `sqlite` baştan açıktır |
| `smtp` | e-posta göndermek |
| `images` | resimlerin başka halleri: küçültülmüş, kırpılmış, başka biçimde |
| `s3` | dosyaları Amazon S3'te ya da onun gibi çalışan bir yerde tutmak |
| `mongodb` | MongoDB bağlantısı; modeller olmadan |

## Komutlar

`noolara KOMUT`, uygulamanın her dizininde çalışır ve `cargo run -- KOMUT` demenin kısa yoludur.
`noolara help` bütün komutları listeler, `noolara help KOMUT` birini ayrıntılı anlatır.

| | |
|---|---|
| Uygulama | `server` `dev` `routes` `about` `generate` `destroy` `stats` `notes` `time:zones` `cache:clear` `tmp:clear` `help` |
| Veritabanı | `db:prepare` `db:migrate` `db:migrate:status` `db:migrate:up` `db:migrate:down` `db:migrate:redo` `db:migrate:reset` `db:rollback` `db:forward` `db:schema:dump` `db:schema:load` `db:version` `db:abort_if_pending_migrations` `db:create` `db:drop` `db:setup` `db:reset` `db:seed` `db:seed:replant` `db:truncate_all` `db:fixtures:load` `db:encryption:init` `dbconsole` |
| İşler, e-postalar, dosyalar | `jobs:work` `jobs:stats` `jobs:failed` `jobs:retry` `jobs:discard` `jobs:clear` `mailbox:receive` `storage:purge_unattached` |
| Gizli bilgiler | `credentials:edit` `credentials:show` `credentials:fetch` `secret` |
| Üreticiler | `scaffold` `scaffold_controller` `resource` `model` `migration` `controller` `authentication` `rich_text` `mailer` `mailbox` `job` `channel` `stimulus` `task` `integration_test` `system_test` |

## Yayına alma

`cargo build --release` her şeyi tek bir dosyada toplar: kodu, şablonları, stilleri, betikleri ve
çevirileri, ayarları ve `public` dizinindekileri. `target/release/blog` dosyasını bir sunucuya
kopyalayıp orada başlatmak yeter:

```sh
export SECRET_KEY_BASE=...    # değerini ./blog secret üretir
./blog db:prepare             # veritabanını oluşturur ya da günceller
./blog                        # production ortamında 3000 numaralı kapıyı dinler
```

Programın yanındaki bir dosya, örneğin `config/settings.toml`, içindekinin yerine geçer. Anahtarlar
programa hiçbir zaman girmez. `noolara new`, GitHub Actions için bir iş akışı ve bir `Dockerfile` da
yazar:

```sh
docker build -t blog .
docker run -d -p 80:3000 -e SECRET_KEY_BASE=... -v blog_storage:/app/storage blog
```

Arka plan işlerini de sunucu yapar; işler, canlı güncellemeler ve önbellek veritabanı üzerinden yürür,
yani ayrıca çalıştırılacak bir şey yoktur. Dosyaları ortak bir yerde, örneğin S3'te tuttukları sürece
bu birden çok sunucu için de geçerlidir. `GET /up`, yük dengeleyicilere her şeyin yolunda olduğunu
söyler.

## noolara'yı geliştirmek

```sh
cargo test --workspace --all-features               # SQLite ile; yalnızca Chrome'un kurulu olması gerekir
cargo test --test generated -- --ignored            # üreticilerle uygulamalar oluşturur ve onları test eder
cargo clippy --workspace --all-features --all-targets
cd examples/blog && cargo test && cargo test --test system
```

`TEST_DATABASE_URL=postgres://user:password@localhost` testleri PostgreSQL'de, `mysql://` ile başlayan
bir adres MySQL'de çalıştırır; testler orada kendi veritabanlarını oluşturur.
`TEST_S3_URL=http://key:secret@localhost:9000/bucket`, gerçek bir S3 servisi isteyen testleri de ekler.
[İş akışı](.github/workflows/ci.yml) her push'ta bunların hepsini yapar.

[`examples/ping_api.rs`](examples/ping_api.rs), noolara'nın başlangıçtaki halidir: ping'lere yanıt
veren küçük bir servis.

## Lisans

MIT. noolara ile birlikte gelen, başkalarına ait betikler
[`src/assets/LICENSES.md`](src/assets/LICENSES.md) dosyasında listelenmiştir.
