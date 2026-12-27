//! Texts with formatting, with files and records in them, on every database.

mod support;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use md5::{Digest, Md5};
use noolara::config::{Config, Environment, StoragePaths};
use noolara::prelude::*;
use noolara::record::{GlobalId, Query};
use noolara::storage::{Memory, PurgeUnattachedJob};
use noolara::testing::{Fixtures, TestClient};
use serde_json::{Value as Json, json};
use std::sync::Arc;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    #[validates(presence)]
    title: String,
    #[validates(presence, length(max = 60))]
    body: HasRichText,
    note: HasRichText,
    #[encrypts]
    secret: HasRichText,
    created_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
}
impl Model for Post {
    async fn before_save(&mut self, _: &Db) -> Result<()> {
        if self.title == "Signed" {
            self.note.set("<p>by us</p>");
        }
        Ok(())
    }
    async fn after_save(&mut self, _: &Db) -> Result<()> {
        if self.title == "Trouble" { Err(Error::msg("no")) } else { Ok(()) }
    }
}

/// Somebody who can be mentioned.
#[derive(Model, Debug, Clone, Default, Serialize)]
struct User {
    id: Id,
    name: String,
    #[model(protected)]
    about: HasRichText,
}
impl Model for User {}
impl Embeddable for User {
    fn plain_text(&self) -> String {
        format!("@{}", self.name)
    }
    fn embedded(query: Query<Self>) -> Query<Self> {
        query.includes("about")
    }
}

/// Something that texts don't know.
#[derive(Model, Debug, Clone, Default, Serialize)]
#[model(table = "users", name = "Admin::Robot")]
struct Robot {
    id: Id,
    name: String,
}
impl Model for Robot {}
impl Embeddable for Robot {
    fn plain_text(&self) -> String {
        self.name.clone()
    }
}

struct CreateTables;
impl Migration for CreateTables {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("posts", |t| {
            t.string("title").not_null();
            t.timestamps();
        });
        s.create_table("users", |t| {
            t.string("name").not_null();
        });
    }
}

const VIEWS: [(&str, &str); 10] = [
    ("layouts/application.html", "<main>{{ content }}</main>"),
    ("posts/show.html", "{{ post.body }}|{{ post.note }}|{{ post.body.html }}|{{ post.body.plain_text }}"),
    ("posts/show.text", "{{ post.body }}"),
    ("posts/show.json", "{\"body\": {{ post.body }}, \"text\": {{ post.body.plain_text }}, \"post\": {{ post }}}"),
    ("posts/show.xml", "<content type=\"html\">{{ post.body }}</content>"),
    ("posts/show.atom", "<content type=\"html\">{{ post.body }}</content>"),
    ("posts/show.svg", "<text>{{ post.body }}</text>"),
    (
        "posts/edit.html",
        "{% call(f) form_with(model=post, url=\"/\") %}{{ f.label(\"body\") }}{{ f.rich_text_area(\"body\", placeholder=\"Write\") }}\n\
         {{ f.text_area(\"note\") }}{{ f.error_for(\"body\") }}{% endcall %}",
    ),
    ("posts/inline.html", "{{ source }}"),
    ("users/_user.html", "<b>{{ user.name }}</b>{% if user.about %} ({{ user.about.html }}){% endif %}\n"),
];

fn routes(r: &mut Router) {
    r.get("/posts/:id/edit", |c: Context| async move {
        let post = Post::query().includes("body, note, secret").find(c.db()?, c.id()?).await?;
        c.render("posts/edit", context! { post })
    });
    r.get("/posts/:id", |c: Context| async move {
        let post = Post::query().includes("body, note, secret").find(c.db()?, c.id()?).await?;
        c.render("posts/show", context! { post })
    });
    r.patch("/posts/:id", |c: Context| async move {
        let mut post = Post::query().includes("body, note, secret").find(c.db()?, c.id()?).await?;
        let params = c.params().expect("post", &["title", "body", "note", "secret"])?;
        match post.update(c.db()?, &params).await {
            Ok(()) => c.json(&Post::query().includes("body, note, secret").find(c.db()?, post.id.required()?).await?),
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "posts/edit", context! { post, errors }),
            Err(e) => Err(e),
        }
    });
}

/// An app whose files are in memory.
struct Site {
    app: App,
    client: TestClient,
    files: Arc<Memory>,
    dir: TempDir,
}

impl Site {
    async fn new(test: &str) -> Site {
        Self::with(test, |app| app).await
    }

    async fn with(test: &str, change: impl FnOnce(Application) -> Application) -> Site {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in VIEWS {
            let path = dir.path().join("app/views").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let mut config = Config::defaults(Environment::Test);
        config.app_name = "blog".into();
        config.root = dir.path().to_path_buf();
        config.database.url = String::new();
        config.storage.service = "files".into();
        config.storage.paths = StoragePaths::none();
        config.mailer.default_url_host = "https://example.com".into();
        config.mailer.default_from = "blog@example.com".into();
        config.views.reload = true;
        config.encryption = Config::load_from(dir.path(), Environment::Test).unwrap().encryption;
        let files = Arc::new(Memory::default());
        let app = Application::with_config(config)
            .database(support::database(&format!("text_{test}")).await)
            .migrations(vec![Box::new(CreateTables)])
            .storage_service("files", files.clone())
            .embeds::<User>()
            .routes(routes);
        let app = change(app).build().await.unwrap();
        app.migrate().await.unwrap();
        Site { client: TestClient::new(app.clone()), app, files, dir }
    }

    fn db(&self) -> &Db {
        self.app.db().unwrap()
    }

    /// The names of the texts that are stored, with what is in the table.
    async fn stored(&self) -> Vec<(String, String)> {
        let rows = Query::<()>::table("action_text_rich_texts").order("record_id, name");
        rows.pluck(self.db(), "name, body").await.unwrap()
    }

    async fn upload(&self, name: &str, content: Vec<u8>) -> Blob {
        self.app.storage().upload(self.db(), Attachable::new(name, content)).await.unwrap()
    }

    /// Render a page with this template.
    async fn page(&self, source: &str, post: &Post) -> String {
        self.try_page(source, post).await.unwrap()
    }

    async fn try_page(&self, source: &str, post: &Post) -> Result<String> {
        self.app.views().render_str(source, &context! { post })
    }

    async fn change(&self, post: &Post, fields: &[(&str, &str)]) -> Json {
        self.client.patch_form(&format!("/posts/{}", post.id), fields).await.assert_ok().json()
    }
}

/// A PNG as far as it says how large the image is.
fn png(width: u32, height: u32) -> Vec<u8> {
    let start: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
    [start, &width.to_be_bytes(), &height.to_be_bytes(), &[8, 6, 0, 0, 0, 0, 0, 0, 0]].concat()
}

/// What the editor sends for an attachment.
fn figure(details: Json, looks: Json) -> String {
    let escape = |json: Json| noolara::support::escape_html(&json.to_string());
    format!(
        "<figure data-trix-attachment=\"{}\" data-trix-attributes=\"{}\" class=\"attachment\">x</figure>",
        escape(details),
        escape(looks)
    )
}

/// The text of an attribute or a field.
fn decoded(html: &str) -> String {
    noolara::support::strip_tags(html)
}

async fn post(site: &Site, body: impl Into<HasRichText>) -> Post {
    Post::create(site.db(), Post { title: "One".into(), body: body.into(), ..Default::default() }).await.unwrap()
}

#[tokio::test]
async fn texts_of_records() -> Result<()> {
    let site = Site::new("records").await;
    let db = site.db();
    let body = "<h1>Hi</h1><div>It's <strong>me</strong></div>";
    let mut post = post(&site, body).await;
    assert!(!post.has_changes());
    let row = |name: &str, body: &str| (name.to_string(), body.to_string());
    assert_eq!(site.stored().await, [row("body", &body.replace('\'', "&#39;"))], "empty ones have no row");

    // It's only there if somebody asks for it.
    let id = post.id.required()?;
    let found = Post::find(db, id).await?;
    assert!(found.body.is_unloaded() && found.body.get().is_err() && !found.has_changes());
    assert_eq!((found.body(db).await?.to_plain_text(), found.note(db).await?), ("Hi\n\nIt's me".into(), RichText::default()));
    let found = Post::query().includes("body, note").first_or_err(db).await?;
    assert_eq!((found.body.get()?, found.note.get()?.source()), (post.body.get()?, ""));
    let mut found = Post::find(db, id).await?;
    found.load(db, "body").await?;
    assert_eq!(found.body, post.body);
    let unknown = Post::query().includes("bodies").first(db).await.unwrap_err().to_string();
    assert_eq!(unknown, "Post has no association `bodies`; it has: body, note, secret");

    // A new text changes the record, the same one doesn't.
    let before = post.updated_at;
    post.body.set(body);
    assert!(!post.has_changes());
    let mut other = Post::find(db, id).await?;
    other.body.set(body);
    other.save(db).await?;
    assert_eq!((Post::find(db, id).await?.updated_at, other.has_changes()), (before, false));
    post.body.set("<p>New</p>");
    assert!(post.has_changes());
    post.save(db).await?;
    assert!(post.updated_at > before && Post::find(db, id).await?.updated_at > before);
    assert_eq!(site.stored().await, [row("body", "<p>New</p>")]);
    assert_eq!(other.body(db).await?.source(), post.body(db).await?.source().replace("<p>New</p>", other.body.get()?.source()));

    // Texts go the way of the record.
    let lost = db
        .transaction(|tx| async move {
            let mut post = Post::query().includes("body").find(&tx, id).await?;
            post.body.set("<p>Lost</p>");
            post.save(&tx).await?;
            assert_eq!(Post::find(&tx, id).await?.body(&tx).await?.to_plain_text(), "Lost");
            Err::<(), _>(Error::msg("no"))
        })
        .await;
    assert!(lost.is_err());
    post.title = "Trouble".into();
    post.body.set("<p>Refused</p>");
    assert!(post.save(db).await.is_err());
    assert!(post.body.has_changes(), "the next attempt writes it");
    assert_eq!(site.stored().await, [row("body", "<p>New</p>")]);
    post.title = "Signed".into();
    post.save(db).await?;
    assert_eq!(site.stored().await, [row("body", "<p>Refused</p>"), row("note", "<p>by us</p>")]);

    // The copy of a record has no texts, but may get them.
    let mut copy = post.dup();
    assert!(copy.body.is_blank() && copy.save(db).await.is_err());
    copy.title = "Copy".into();
    copy.body = post.body.clone();
    copy.save(db).await?;
    assert_eq!(
        Post::query().includes("body").all(db).await?.iter().map(|post| post.body.get().unwrap().to_plain_text()).collect::<Vec<_>>(),
        ["Refused", "Refused"]
    );

    // An empty text stays as an empty row.
    post.note.set("");
    post.title = "One".into();
    post.save(db).await?;
    assert_eq!(site.stored().await.iter().filter(|(name, _)| name == "note").collect::<Vec<_>>(), [&row("note", "")]);
    post.destroy(db).await?;
    assert_eq!(site.stored().await, [row("body", "<p>Refused</p>")]);
    Ok(())
}

#[tokio::test]
async fn what_is_checked() -> Result<()> {
    let site = Site::new("checked").await;
    let db = site.db();
    let problems = async |post: &mut Post| match post.save(db).await {
        Err(Error::RecordInvalid(errors)) => errors.full_messages(),
        other => panic!("{other:?}"),
    };
    let mut post = Post { title: "One".into(), ..Default::default() };
    assert_eq!(problems(&mut post).await, ["Body can't be blank"]);
    post.body.set("<div><br></div>");
    assert_eq!(problems(&mut post).await, ["Body can't be blank"]);
    post.body.set(format!("<p title=\"{}\">{}</p>", "x".repeat(99), "é".repeat(61)));
    assert_eq!(problems(&mut post).await, ["Body is too long (maximum is 60 characters)"]);
    post.body.set(format!("<p title=\"{}\">{}</p>", "x".repeat(99), "é".repeat(60)));
    post.save(db).await?;

    // The stored text counts for those who don't have it.
    let mut found = Post::find(db, post.id.required()?).await?;
    found.title = "Two".into();
    found.save(db).await?;
    assert_eq!(found.body, post.body);
    found.body.set("");
    assert_eq!(problems(&mut found).await, ["Body can't be blank"]);
    Ok(())
}

#[tokio::test]
async fn encrypted_texts() -> Result<()> {
    let site = Site::new("encrypted").await;
    let db = site.db();
    let mut post = Post { title: "One".into(), body: "x".into(), secret: "<p>Treasure</p>".into(), ..Default::default() };
    post.save(db).await?;
    let stored = site.stored().await;
    assert_eq!((stored[0].0.as_str(), stored[1].0.as_str()), ("body", "secret"));
    assert!(!stored[1].1.contains("Treasure") && stored[1].1.len() > 20, "{stored:?}");
    let found = Post::query().includes("secret").first_or_err(db).await?;
    assert_eq!(found.secret.get()?.source(), "<p>Treasure</p>");
    let mut found = Post::find(db, post.id.required()?).await?;
    assert_eq!(found.secret(db).await?.to_plain_text(), "Treasure");
    // It's another text each time, but nothing has changed.
    found.secret.set("<p>Treasure</p>");
    found.save(db).await?;
    assert_eq!(site.stored().await, stored);
    found.secret.set("<p>Gone</p>");
    found.save(db).await?;
    assert_ne!(site.stored().await, stored);
    assert_eq!(Post::query().includes("secret").first_or_err(db).await?.secret.get()?.to_plain_text(), "Gone");
    Ok(())
}

#[tokio::test]
async fn files_in_texts() -> Result<()> {
    let site = Site::new("files").await;
    let (db, storage) = (site.db(), site.app.storage());
    let (photo, report) = (site.upload("Ada & me.png", png(40, 30)).await, site.upload("report.pdf", b"%PDF-1.7 abc".to_vec()).await);
    let mut text = RichText::from("<div>Look:</div>");
    text.embed(&photo)?;
    text.append(format!("<p>and {}!</p>", report.attachment_html()?));
    let post = post(&site, text).await;

    // The database has names, not addresses or tokens.
    let expected = format!(
        "<div>Look:</div><action-text-attachment gid=\"gid://blog/ActiveStorage::Blob/{}\" content-type=\"image/png\" \
         filename=\"Ada &amp; me.png\" filesize=\"33\" width=\"40\" height=\"30\"></action-text-attachment>\
         <p>and <action-text-attachment gid=\"gid://blog/ActiveStorage::Blob/{}\" content-type=\"application/pdf\" \
         filename=\"report.pdf\" filesize=\"12\"></action-text-attachment>!</p>",
        photo.id, report.id
    );
    assert_eq!(site.stored().await[0].1, expected);
    let mut found = Post::query().includes("body").first_or_err(db).await?;
    assert_eq!(found.body, post.body);
    let files: Vec<&str> = found.body.get()?.embedded::<Blob>().iter().map(|file| file.filename.as_str()).collect();
    assert_eq!(files, ["Ada & me.png", "report.pdf"]);
    assert_eq!(found.body.get()?.to_plain_text(), "Look:\n[Ada & me.png]\n\nand [report.pdf]!");

    // Pages show an image, or a link to the file.
    let page = site.page("{{ post.body }}", &found).await;
    let url = storage.url(&report)?;
    for expected in [
        "<div class=\"trix-content\"><div>Look:</div><figure class=\"attachment attachment--preview attachment--png\">",
        " alt=\"Ada &amp; me.png\" height=\"30\" width=\"40\">",
        "<span class=\"attachment__name\">Ada &amp; me.png</span> <span class=\"attachment__size\">33 Bytes</span>",
        "<p>and <figure class=\"attachment attachment--file attachment--pdf\">",
        &format!("<a href=\"{url}\" class=\"attachment__name\">report.pdf</a> <span class=\"attachment__size\">12 Bytes</span>"),
        "</figcaption>\n</figure>!</p></div>",
    ] {
        assert!(page.contains(expected), "{expected}\n\n{page}");
    }
    assert_eq!(
        site.page("{% for file in post.body.files %}{{ file.filename }},{% endfor %}", &found).await,
        "Ada &amp; me.png,report.pdf,"
    );

    let mut described = Post::default();
    described.body.set(report.attachment_html()?.replace("></", " caption=\"It's new\"></"));
    described.load(db, "body").await?;
    let page = site.page("{{ post.body.html }}", &described).await;
    assert!(page.contains(&format!("<figcaption class=\"attachment__caption\">\n    <a href=\"{url}\">It&#39;s new</a>\n")), "{page}");

    // The cleanup leaves them alone as long as a text has them.
    let left = async |blob: &Blob| Blob::exists(db, blob.id.required()?).await;
    let clean_up = async || {
        site.client.travel(3.days());
        site.app.jobs().perform_later(PurgeUnattachedJob::default()).await?;
        site.app.jobs().perform_enqueued().await?;
        site.client.travel_back();
        Ok::<_, Error>(())
    };
    clean_up().await?;
    assert!(left(&photo).await? && left(&report).await?);
    let without_photo = found.body.get()?.source().split_once("<p>").unwrap().1.to_string();
    found.body.set(RichText::default());
    let mut text = post.body.get()?.clone();
    text.edit(|_| format!("<p>{without_photo}"));
    found.body.set(text);
    found.save(db).await?;
    clean_up().await?;
    assert!(!left(&photo).await? && left(&report).await?);
    assert!(!site.files.keys().contains(&photo.key));
    found.destroy(db).await?;
    clean_up().await?;
    assert!(!left(&report).await?);
    assert_eq!(site.files.keys(), [""; 0]);

    // What is gone leaves a mark.
    let mut text = RichText::from("<p>See");
    text.embed(&report)?;
    text.append("</p>");
    let mut lost = Post { title: "Lost".into(), body: text.source().into(), ..Default::default() };
    lost.body.set(format!("<p>See {}</p>", report.attachment_html()?));
    lost.save(db).await?;
    assert_eq!(site.page("{{ post.body }}", &lost).await, "<div class=\"trix-content\"><p>See ☒</p></div>");
    assert_eq!(lost.body.get()?.to_plain_text(), "See ☒");
    Ok(())
}

#[cfg(feature = "images")]
#[tokio::test]
async fn previews_in_texts() -> Result<()> {
    use noolara::storage::{Previewer, Variation};

    /// Shows the same for all PDFs.
    struct Covers;
    impl Previewer for Covers {
        fn accepts(&self, blob: &Blob) -> bool {
            blob.content_type == "application/pdf"
        }
        async fn preview(&self, _: &Blob, _: &std::path::Path) -> Result<Vec<u8>> {
            Ok(png(40, 30))
        }
    }
    let site = Site::with("previews", |app| app.previewer(Covers)).await;
    let (db, storage) = (site.db(), site.app.storage());
    let report = site.upload("report.pdf", b"%PDF-1.7 abc".to_vec()).await;
    let plain = report.attachment_html()?;
    let post = post(&site, format!("{plain}{}", plain.replace("></", " caption=\"It's new\"></"))).await;
    let (url, image) = (storage.url(&report)?, storage.variant_url(&report.preview(Variation::new().resize_to_limit(1024, 768))?)?);
    let page = site.page("{{ post.body.html }}", &post).await;
    let figure = |alt: &str, caption: &str| {
        format!(
            "<figure class=\"attachment attachment--preview attachment--pdf\">\n  <a href=\"{url}\"><img src=\"{image}\" alt=\"{alt}\"></a>\n  \
             <figcaption class=\"attachment__caption\">\n    {caption}\n  </figcaption>\n</figure>"
        )
    };
    let name = format!("<a href=\"{url}\" class=\"attachment__name\">report.pdf</a> <span class=\"attachment__size\">12 Bytes</span>");
    assert_eq!(page, figure("report.pdf", &name) + &figure("It&#39;s new", "It&#39;s new"));
    // The editor shows the image as well.
    let form = site.client.get(&format!("/posts/{}/edit", post.id)).await.assert_ok().body;
    assert!(form.contains(&format!("&amp;quot;url&amp;quot;:&amp;quot;{image}&amp;quot;")), "{form}");
    assert!(form.contains("&amp;quot;previewable&amp;quot;:true"), "{form}");
    // Later, its size is known.
    storage.preview(&report, Variation::new())?;
    let _ = report.preview(Variation::new())?.process(db).await;
    let post = Post::query().includes("body").first_or_err(db).await?;
    let page = site.page("{{ post.body.html }}", &post).await;
    assert!(page.contains(&format!("<img src=\"{image}\" alt=\"report.pdf\" height=\"30\" width=\"40\"></a>")), "{page}");
    Ok(())
}

#[tokio::test]
async fn what_browsers_send() -> Result<()> {
    let site = Site::new("browsers").await;
    let db = site.db();
    let post = post(&site, "<p>Old</p>").await;
    let (photo, secret) = (site.upload("me.png", png(4, 3)).await, site.upload("secret.txt", b"psst".to_vec()).await);
    let sgid = photo.attachable_sgid()?;
    let details = json!({ "sgid": sgid, "contentType": "text/html", "filename": "<b>.html", "filesize": 1, "url": "javascript:x()" });
    let sent = format!("<div>Hi\r\nyou{}</div>", figure(details, json!({ "caption": "It's <me>", "presentation": "gallery" })));
    site.change(&post, &[("post[body]", &sent)]).await;
    let name = |id: &str| format!("gid=\"gid://blog/ActiveStorage::Blob/{id}\"");
    assert_eq!(
        site.stored().await[0].1,
        format!(
            "<div>Hi\nyou<action-text-attachment {} content-type=\"image/png\" filename=\"me.png\" filesize=\"33\" width=\"4\" \
             height=\"3\" presentation=\"gallery\" caption=\"It&#39;s &lt;me&gt;\"></action-text-attachment></div>",
            name(&photo.id.to_string())
        ),
        "what is known of the file is what the storage knows"
    );
    let page = site.client.get(&format!("/posts/{}", post.id)).await.assert_ok().body;
    assert!(
        page.contains("<figcaption class=\"attachment__caption\">\n    It&#39;s &lt;me&gt;\n") || page.contains("It&#39;s &lt;me&gt;"),
        "{page}"
    );

    // The editor gets it back, with a new token.
    let edit = site.client.get(&format!("/posts/{}/edit", post.id)).await.assert_ok().body;
    let value = edit.split("id=\"post_body_trix_input_post_").nth(1).unwrap().split("value=\"").nth(1).unwrap().split('"').next().unwrap();
    let value = decoded(value);
    assert!(value.starts_with("<div>Hi\nyou<figure data-trix-attachment=\""), "{value}");
    assert!(edit.contains("<trix-editor id=\"post_body\" input=\"post_body_trix_input_post_"), "{edit}");
    let before = site.stored().await;
    site.change(&post, &[("post[body]", &value)]).await;
    assert_eq!(site.stored().await, before, "sending the form again changes nothing");

    // Nobody can show files or records that nobody has given them.
    let other_purpose = GlobalId::sign(&secret.to_global_id()?, "download", None)?;
    let forged = [
        format!("<action-text-attachment {}></action-text-attachment>", name(&secret.id.to_string())),
        format!("<action-text-attachment sgid=\"{}\"></action-text-attachment>", secret.id),
        format!("<action-text-attachment sgid=\"{other_purpose}\"></action-text-attachment>"),
        figure(json!({ "gid": format!("gid://blog/ActiveStorage::Blob/{}", secret.id), "contentType": "text/plain" }), json!({})),
        figure(json!({ "sgid": format!("{}x", secret.attachable_sgid()?) }), json!({})),
        figure(json!({ "sgid": { "a": 1 } }), json!([])),
    ];
    for html in forged {
        let changed = site.change(&post, &[("post[body]", &html)]).await;
        assert_eq!(changed["body"], "☒", "{html}");
        assert!(!site.stored().await[0].1.contains("gid"), "{html}: {:?}", site.stored().await);
    }

    // Scripts don't get to pages, whatever they hide in.
    let harmful = [
        ("<script>x()</script><b onclick=\"x()\">b</b>", "<b>b</b>"),
        ("<a href=\"javascript:x()\">a</a><img src=\"data:text/html,x\" onerror=\"x()\">", "<a>a</a><img>"),
        ("<iframe src=\"/x\"></iframe><style>*{}</style><form action=\"/x\">f</form>", "f"),
        ("<div data-controller=\"x\" data-action=\"click->x#y\" id=\"flash\" style=\"position: fixed\">d</div>", "<div>d</div>"),
    ];
    for (html, expected) in harmful {
        let changed = site.change(&post, &[("post[body]", html)]).await;
        assert_eq!(changed["body"], expected, "{html}");
    }
    let content = |content: &str| figure(json!({ "contentType": "text/html", "content": content }), json!({}));
    let changed = site.change(&post, &[("post[body]", &content("<hr><script>x()</script><u onclick='x()'>c</u>"))]).await;
    assert_eq!(changed["body"], "<figure class=\"attachment attachment--content\"><hr><u>c</u></figure>");
    let image = |url: &str| figure(json!({ "contentType": "image", "url": url, "width": 20, "height": "\"x" }), json!({ "caption": "C" }));
    let changed = site.change(&post, &[("post[body]", &image("https://example.org/a.png?b&c"))]).await;
    let shown = changed["body"].as_str().unwrap();
    assert!(shown.contains("<img alt=\"C\" src=\"https://example.org/a.png?b&amp;c\" width=\"20\">"), "{shown}");
    let changed = site.change(&post, &[("post[body]", &format!("x{}", image("javascript:x()")))]).await;
    assert_eq!(changed["body"], "x☒");

    // Other fields of forms keep names, too.
    let note = format!("<p>{}</p>", figure(json!({ "sgid": sgid }), json!({})));
    site.change(&post, &[("post[body]", "x"), ("post[note]", &note)]).await;
    let before = site.stored().await;
    let edit = site.client.get(&format!("/posts/{}/edit", post.id)).await.assert_ok().body;
    let area = edit.split("name=\"post[note]\"").nth(1).unwrap().split_once('>').unwrap().1.split("</textarea>").next().unwrap();
    // Browsers skip the first line break.
    let area = decoded(area.strip_prefix('\n').unwrap());
    assert!(area.contains("<action-text-attachment ") && area.contains(" sgid=\"") && !area.contains(" gid="), "{area}");
    site.change(&post, &[("post[note]", &area)]).await;
    assert_eq!(site.stored().await, before);

    // What isn't valid stays in the form. The record keeps what it had.
    let long = format!("<p>{}</p>{}", "y".repeat(70), figure(json!({ "sgid": sgid }), json!({})));
    let form = site.client.patch_form(&format!("/posts/{}", post.id), &[("post[body]", &long)]).await.assert_status(422).body;
    assert!(form.contains("yyyy") && form.contains("Body is too long") && form.contains("&amp;quot;sgid&amp;quot;"), "{form}");
    assert_eq!(site.stored().await, before);
    let nonsense = json!({ "post": { "body": { "a": 1 }, "title": "T" } });
    site.client.patch_json(&format!("/posts/{}", post.id), &nonsense).await.assert_ok();
    assert_eq!(site.stored().await, before);
    assert_eq!(Post::query().first_or_err(db).await?.title, "T");
    Ok(())
}

#[tokio::test]
async fn texts_on_pages() -> Result<()> {
    let site = Site::new("pages").await;
    let post = post(&site, "<h1>A &amp; B</h1><div><a href=\"/x\">it's</a></div>").await;
    let (path, html) = (format!("/posts/{}", post.id), "<h1>A &amp; B</h1><div><a href=\"/x\">it&#39;s</a></div>");
    let show = async |format: &str| site.client.get(&format!("{path}{format}")).await.assert_ok().body;
    assert_eq!(show("").await, format!("<main><div class=\"trix-content\">{html}</div>||{html}|A &amp; B\n\nit&#39;s</main>"));
    assert_eq!(show(".text").await, "A & B\n\nit's");
    let api: Json = serde_json::from_str(&show(".json").await)?;
    assert_eq!((&api["body"], &api["text"], &api["post"]["body"]), (&json!(html), &json!("A & B\n\nit's"), &json!(html)));
    assert_eq!(show(".xml").await, format!("<content type=\"html\">{}</content>", noolara::support::escape_html(html)));
    let feed = noolara::support::escape_html(&html.replace("\"/x\"", "\"http://localhost/x\""));
    assert_eq!(show(".atom").await, format!("<content type=\"html\">{feed}</content>"));
    assert_eq!(show(".svg").await, "<text>A &amp; B\n\nit&#39;s</text>");

    // Whatever a template does with it, it's never more than what pages may show.
    let evil = "<p>x<b onclick=\"x()\">y</b><script>z()</script></p>";
    let mut post = Post { title: "Evil".into(), body: evil.into(), ..Default::default() };
    let (clean, text) = ("<p>x<b>y</b></p>", "xy");
    let page = format!("<div class=\"trix-content\">{clean}</div>");
    for (template, expected) in [
        ("{{ post.body }}", page.clone()),
        ("{{ post.body | safe }}", page.clone()),
        ("{{ raw(post.body) }}", page.clone()),
        ("{{ post.body | raw }}", page.clone()),
        ("{{ post.body.html | safe }}", clean.into()),
        ("{{ post.body ~ \"!\" }}", noolara::support::escape_html(&page) + "!"),
        ("{% set body %}{{ post.body }}{% endset %}{{ body }}", page.clone()),
        ("{{ content_tag(\"td\", post.body) }}", format!("<td>{page}</td>")),
        ("{{ link_to(post.body, \"/\", title=post.body) }}", format!("<a href=\"/\" title=\"{text}\">{page}</a>")),
        ("{{ sanitize(post.body, tags=[\"p\"]) }}", "<p>xy</p>".into()),
        ("{{ strip_tags(post.body) }}", text.into()),
        ("{{ truncate(post.body, length=1, omission=\"\") }}", "x".into()),
        ("{{ simple_format(post.body) }}", format!("<p>{text}</p>")),
        ("{% if post.body %}yes{% endif %}{% if not post.note %}no{% endif %}", "yesno".into()),
        ("{{ post.body.links | length }}{{ post.body.files | length }}{{ post.body.nothing is defined }}", "00false".into()),
        ("{{ post.body.plain_text | upper }}", "XY".into()),
        ("{{ {\"body\": post.body} | tojson }}", format!("{{\"body\":\"{}\"}}", clean.replace('<', "\\u003c").replace('>', "\\u003e"))),
        ("<script>show(\"{{ post.body | j }}\", {{ post.body.html | tojson }})</script>", String::new()),
    ] {
        let shown = site.page(template, &post).await;
        assert!(!shown.contains("onclick") && !shown.contains("z()"), "{template}: {shown}");
        if !expected.is_empty() {
            assert_eq!(shown, expected, "{template}");
        }
    }

    // A template can't load anything itself, so it says what is missing.
    let saved = Post::find(site.db(), Post::query().first_or_err(site.db()).await?.id.required()?).await?;
    let problem = site.try_page("{{ post.body }}", &saved).await.unwrap_err().to_string();
    assert!(problem.contains("includes(\"body\")"), "{problem}");
    let photo = site.upload("a.png", png(1, 1)).await;
    post.body.set(format!("x{}", photo.attachment_html()?));
    for template in ["{{ post.body }}", "{{ post.body | safe }}", "{{ post.body.html }}", "{{ link_to(post.body, \"/\") }}"] {
        let problem = site.try_page(template, &post).await.unwrap_err().to_string();
        assert!(problem.contains("nobody has looked up the files and records in this text"), "{template}: {problem}");
    }
    assert!(serde_json::to_string(&post).unwrap_err().to_string().contains("nobody has looked up"));
    post.load(site.db(), "body").await?;
    assert!(site.page("{{ post.body }}", &post).await.contains("a.png"));

    // The app decides what its texts look like.
    let own = |name: &str, source: &str| {
        let dir = site.dir.path().join("app/views/rich_text");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), source).unwrap();
    };
    own("_text.html", "<article>{{ content }}</article>");
    own("_file.html", "<i>{{ file.filename }}|{{ extension }}|{{ in_gallery }}</i>\n");
    let post = Post::query().includes("body").first_or_err(site.db()).await?;
    assert_eq!(site.page("{{ post.body }}", &post).await, format!("<article>{html}</article>"));
    let mut post = post;
    let gallery = format!("<div>{0}{0}</div>", photo.attachment_html()?.replace("></", " presentation=\"gallery\"></"));
    post.body.set(gallery);
    post.load(site.db(), "body").await?;
    let one = "<i>a.png|png|true</i>";
    let expected = format!("<article><div class=\"attachment-gallery attachment-gallery--2\">\n{one}\n{one}\n</div></article>");
    assert_eq!(site.page("{{ post.body }}", &post).await, expected);
    Ok(())
}

#[tokio::test]
async fn what_apps_allow() -> Result<()> {
    let site = Site::with("allowed", |app| {
        app.sanitize_rich_text(|allowed| {
            allowed.tags.push("table".into());
            allowed.tags.retain(|tag| tag != "h1");
        })
    })
    .await;
    let post = post(&site, "<h1>H</h1><table onclick=\"x()\"><tr><td>T</td></tr></table>").await;
    assert_eq!(site.page("{{ post.body.html }}", &post).await, "H<table>T</table>");
    Ok(())
}

#[tokio::test]
async fn records_in_texts() -> Result<()> {
    let site = Site::new("mentions").await;
    let db = site.db();
    let mut ada = User::create(db, User { name: "Ada <3".into(), ..Default::default() }).await?;
    let bob = User::create(db, User { name: "Bob".into(), ..Default::default() }).await?;
    let html = format!("<p>Hi {} and {}!</p>", ada.attachment_html()?, bob.attachment_html()?);
    let post = post(&site, html).await;
    let page = async || {
        let post = Post::query().includes("body").first_or_err(db).await?;
        Ok::<_, Error>((site.page("{{ post.body.html }}", &post).await, post.body.get()?.to_plain_text()))
    };
    assert_eq!(page().await?, ("<p>Hi <b>Ada &lt;3</b> and <b>Bob</b>!</p>".into(), "Hi @Ada <3 and @Bob!".into()));
    let names: Vec<&str> = post.body.get()?.embedded::<User>().iter().map(|user| user.name.as_str()).collect();
    assert_eq!((names, post.body.get()?.embedded::<Blob>().len()), (vec!["Ada <3", "Bob"], 0));

    // It's always the record as it is now, with everything that its partial needs.
    ada.name = "Ada".into();
    ada.about.set(format!("friend of {}", bob.attachment_html()?));
    ada.save(db).await?;
    bob.destroy(db).await?;
    assert_eq!(page().await?, ("<p>Hi <b>Ada</b> (friend of ☒) and ☒!</p>".into(), "Hi @Ada and ☒!".into()));

    // Somebody who speaks of themselves doesn't do that forever.
    ada.about.set(format!("I'm {}", ada.attachment_html()?));
    ada.save(db).await?;
    let (html, _) = page().await?;
    assert_eq!(html.matches("<b>Ada</b> (I&#39;m ").count(), 3, "{html}");

    // Only those that the app has told us about.
    let robot = Robot::query().first_or_err(db).await?;
    let problem = robot.attachment_html().unwrap_err().to_string();
    assert_eq!(problem, "texts can't have a Admin::Robot, as long as the application isn't told: `.embeds::<Admin::Robot>()`");
    assert!(RichText::default().embed(&robot).is_err() && RichText::default().embed(&User::default()).is_err());

    // The editor shows them, too.
    let edit = site.page("{% call(f) form_with(model=post, url=\"/\") %}{{ f.rich_text_area(\"body\") }}{% endcall %}", &post).await;
    let value = edit.split("id=\"post_body_trix_input_post").nth(1).unwrap().split("value=\"").nth(1).unwrap();
    let value = value.split('"').next().unwrap().replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&");
    let details = value.replace("&quot;", "\"");
    assert!(details.contains("\"content\":\"\\u003cb\\u003eBob\\u003c/b\\u003e\"") && details.contains("\"sgid\":\""), "{details}");
    Ok(())
}

#[tokio::test]
async fn editors_without_a_form() -> Result<()> {
    let site = Site::new("editors").await;
    let photo = site.upload("me.png", png(4, 3)).await;
    let post = post(&site, format!("<p>\"Me\"</p>{}", photo.attachment_html()?)).await;
    let page = async |template: &str| site.page(template, &post).await;

    let empty = page("{{ rich_text_area_tag(\"search[text]\") }}").await;
    assert!(
        empty.starts_with("<input type=\"hidden\" name=\"search[text]\" id=\"search_text_trix_input\" value=\"\" autocomplete=\"off\">")
    );
    assert!(empty.contains("<trix-editor id=\"search_text\" input=\"search_text_trix_input\" data-direct-upload-url=\""), "{empty}");
    assert!(empty.ends_with(" class=\"trix-content\"></trix-editor>"), "{empty}");

    // What visitors have sent comes back as it is: only the editor sees it, and that is careful.
    let sent = page("{{ rich_text_area_tag(\"text\", \"<b>x</b> & \\\"y\\\"\", class=\"large\", autofocus=true) }}").await;
    assert!(sent.contains(" value=\"&lt;b&gt;x&lt;/b&gt; &amp; &quot;y&quot;\"") && sent.contains(" class=\"large\""), "{sent}");
    let text = page("{{ rich_text_area_tag(\"text\", post.body) }}").await;
    assert!(text.contains(" value=\"&lt;p&gt;&amp;quot;Me&amp;quot;&lt;/p&gt;&lt;figure data-trix-attachment=&quot;{"), "{text}");
    assert!(!text.contains("gid://"), "names of records without a signature mean nothing to us: {text}");
    Ok(())
}

#[tokio::test]
async fn texts_in_fixtures() -> Result<()> {
    let site = Site::new("fixtures").await;
    let dir = site.dir.path().join("tests/fixtures");
    std::fs::create_dir_all(dir.join("action_text"))?;
    std::fs::write(dir.join("posts.yml"), "first:\n  title: First\n")?;
    std::fs::write(dir.join("users.yml"), "ada:\n  name: Ada\n")?;
    let ada = "<action-text-attachment gid=\"gid://app/User/{{ id(\"ada\") }}\"></action-text-attachment>";
    let texts = format!(
        "first_body:\n  record: first (Post)\n  name: body\n  body: <p>Thanks, {ada}</p>\n\
         about_ada:\n  record: ada (User)\n  name: about\n  body: Mathematician\n"
    );
    std::fs::write(dir.join("action_text/rich_texts.yml"), texts)?;
    let fixtures = Fixtures::load(site.db(), &dir).await?;
    let mut post: Post = fixtures.find(site.db(), "first").await?;
    post.load(site.db(), "body").await?;
    assert_eq!(site.page("{{ post.body.html }}", &post).await, "<p>Thanks, <b>Ada</b> (Mathematician)</p>");
    Ok(())
}

#[tokio::test]
async fn texts_in_mails() -> Result<()> {
    let site = Site::new("mails").await;
    let views = site.dir.path().join("app/views/post_mailer");
    std::fs::create_dir_all(&views)?;
    std::fs::write(views.join("news.html"), "{{ post.body }}")?;
    std::fs::write(views.join("news.text"), "{{ post.body }}")?;
    let photo = site.upload("me.png", png(4, 3)).await;
    let mut text = RichText::from("<p>See <a href=\"/posts\">more</a> <a href=\"https://example.org\">there</a></p>");
    text.embed(&photo)?;
    let post = post(&site, text).await;
    let mail = site.app.mailer().compose("post_mailer/news", context! { post })?;
    let html = mail.html_body.unwrap();
    assert!(html.contains("<a href=\"https://example.com/posts\">more</a> <a href=\"https://example.org\">there</a>"), "{html}");
    assert!(html.contains("<img src=\"https://example.com/storage/"), "{html}");
    assert_eq!(mail.text_body.as_deref(), Some("See more there\n\n[me.png]"));
    Ok(())
}

#[tokio::test]
async fn names_of_records() -> Result<()> {
    let site = Site::new("names").await;
    let db = site.db();
    let user = User::create(db, User { name: "Ada".into(), ..Default::default() }).await?;
    let name = user.to_global_id()?;
    assert_eq!((name.to_string(), name.model(), name.id()), (format!("gid://blog/User/{}", user.id), "User", user.id.to_string().as_str()));
    assert_eq!(name.find::<User>(db).await?.unwrap().name, "Ada");
    assert_eq!(name.to_string().parse::<GlobalId>()?, name);
    let robot = Robot::query().first_or_err(db).await?.to_global_id()?;
    assert_eq!(robot.model(), "Admin::Robot");
    assert!(robot.find::<Robot>(db).await?.is_some());
    assert!(robot.find::<User>(db).await?.is_none(), "that's another model");

    let token = name.sign("invite", 1.days())?;
    assert_eq!(GlobalId::verify("invite", &token)?, Some(name.clone()));
    assert_eq!((GlobalId::verify("login", &token)?, GlobalId::verify("invite", &format!("{token}x"))?), (None, None));
    let forever = name.sign("invite", None)?;
    site.client.travel(2.days());
    assert_eq!((GlobalId::verify("invite", &token)?, GlobalId::verify("invite", &forever)?), (None, Some(name.clone())));
    site.client.travel_back();
    user.destroy(db).await?;
    assert!(name.find::<User>(db).await?.is_none());
    assert!(User::default().to_global_id().is_err());
    Ok(())
}

#[tokio::test]
async fn files_that_are_sent_while_somebody_writes() -> Result<()> {
    let site = Site::new("direct").await;
    let post = post(&site, "x").await;
    let edit = site.client.get(&format!("/posts/{}/edit", post.id)).await.assert_ok().body;
    let attribute = |name: &str| edit.split(&format!(" {name}=\"")).nth(1).unwrap().split('"').next().unwrap().to_string();
    assert_eq!(attribute("data-blob-url-template"), "/storage/blobs/:signed_id/:filename");
    let content = png(3, 4);
    let checksum = BASE64.encode(Md5::digest(&content));
    let about = json!({ "blob": { "filename": "me.png", "content_type": "image/png", "byte_size": content.len(), "checksum": checksum } });
    let upload: Json = site.client.post_json(&attribute("data-direct-upload-url"), &about).await.assert_ok().json();
    let body = figure(json!({ "sgid": upload["attachable_sgid"], "contentType": "image/png" }), json!({}));
    let changed = site.change(&post, &[("post[body]", &format!("y{body}"))]).await;
    assert_eq!(changed["body"], "y☒", "nothing has arrived yet");
    let put = Request::new("PUT", upload["direct_upload"]["url"].as_str().unwrap()).with_body(content);
    site.client.request(put).await.assert_status(204);
    let changed = site.change(&post, &[("post[body]", &format!("y{body}"))]).await;
    assert!(changed["body"].as_str().unwrap().contains("height=\"4\" width=\"3\""), "{changed}");
    Ok(())
}
