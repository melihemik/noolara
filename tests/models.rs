//! Associations, dirty tracking, callbacks, keys and bulk writes. Runs on every database, see
//! `support::database`.

mod support;

use noolara::prelude::*;
use noolara::record::{Change, Dialect, Migrator};
use noolara::support::time::now;
use noolara::{Error, Result};
use serde_json::json;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Author {
    pub id: Id,
    #[validates(presence)]
    #[normalizes(squish)]
    pub name: String,
    #[validates(email, uniqueness(case_sensitive = false), allow_blank)]
    #[normalizes(strip, downcase, blank_to_none)]
    pub email: Option<String>,
    #[secure_token]
    #[normalizes(downcase)]
    pub token: String,
    pub articles_count: i64,
    #[has_many(dependent = "destroy", nested(allow_destroy, reject_blank))]
    pub articles: HasMany<Article>,
    #[has_many(through = "articles")]
    pub comments: HasMany<Comment>,
    #[has_one(dependent = "destroy", nested(allow_destroy))]
    pub profile: HasOne<Profile>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Profile {
    pub id: Id,
    #[validates(presence)]
    pub bio: String,
    pub author_id: i64,
    pub author: BelongsTo<Author>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Article {
    pub id: Id,
    #[validates(presence, length(max = 30))]
    pub title: String,
    pub body: Option<String>,
    /// `draft` by default, says the database.
    pub status: Option<String>,
    pub views: i64,
    pub featured: bool,
    pub author_id: i64,
    #[belongs_to(counter_cache, touch)]
    pub author: BelongsTo<Author>,
    #[has_many(dependent = "delete_all", scope = |comments| comments.order("comments.id"))]
    pub comments: HasMany<Comment>,
    #[has_and_belongs_to_many]
    pub tags: HasMany<Tag>,
    #[has_many(as = "imageable", dependent = "destroy")]
    pub pictures: HasMany<Picture>,
    /// Filled by queries that select it.
    #[model(attribute)]
    pub title_length: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Comment {
    pub id: Id,
    #[validates(presence)]
    pub body: String,
    pub article_id: i64,
    pub article: BelongsTo<Article>,
    pub author_id: Option<i64>,
    pub author: BelongsTo<Author>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Tag {
    pub id: Id,
    #[validates(presence, uniqueness)]
    pub name: String,
    #[has_and_belongs_to_many]
    pub articles: HasMany<Article>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Picture {
    pub id: Id,
    pub url: String,
    pub imageable_type: String,
    pub imageable_id: i64,
}

impl Model for Author {}
impl Model for Profile {
    /// Says goodbye to the author, who may be gone too.
    async fn after_destroy_commit(&self, db: &Db) -> Result<()> {
        assert_eq!(self.author(db).await?.id, self.author_id);
        Ok(())
    }
}
impl Model for Article {}
impl Model for Comment {}
impl Model for Tag {}
impl Model for Picture {}

struct CreateBlog;
impl Migration for CreateBlog {
    fn version(&self) -> &'static str {
        "1"
    }
    fn name(&self) -> &'static str {
        "CreateBlog"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("authors", |t| {
            t.string("name").not_null();
            t.string("email").unique();
            t.string("token").not_null();
            t.bigint("articles_count").not_null().default(0);
            t.timestamps();
        });
        s.create_table("profiles", |t| {
            t.string("bio").not_null();
            t.references("author").not_null().foreign_key("authors");
        });
        s.create_table("articles", |t| {
            t.string("title").not_null();
            t.text("body");
            t.string("status").not_null().default("draft");
            t.bigint("views").not_null().default(0);
            t.boolean("featured").not_null().default(false);
            t.references("author").not_null().foreign_key("authors");
            t.timestamps();
        });
        s.create_table("comments", |t| {
            t.string("body").not_null();
            t.references("article").not_null();
            t.references("author");
        });
        s.create_table("tags", |t| {
            t.string("name").not_null().unique();
        });
        s.create_join_table("articles", "tags");
        s.create_table("pictures", |t| {
            t.string("url").not_null();
            t.string("imageable_type").not_null();
            t.bigint("imageable_id").not_null();
        });
    }
}

async fn migrated(test: &str, migration: impl Migration + 'static) -> Db {
    let db = support::database(test).await;
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(migration)];
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    db
}

async fn blog(test: &str) -> Db {
    migrated(test, CreateBlog).await
}

async fn author(db: &Db, name: &str) -> Author {
    Author::create(db, Author { name: name.into(), ..Default::default() }).await.unwrap()
}

async fn article(db: &Db, author: &Author, title: &str) -> Article {
    author.articles().create(db, Article { title: title.into(), ..Default::default() }).await.unwrap()
}

async fn comment(db: &Db, article: &Article, author: Option<&Author>, body: &str) -> Comment {
    let comment = Comment { body: body.into(), author_id: author.and_then(|a| *a.id), ..Default::default() };
    article.comments().create(db, comment).await.unwrap()
}

fn names(changes: &[Change]) -> Vec<&'static str> {
    changes.iter().map(|c| c.attribute).collect()
}

fn titles(articles: &[Article]) -> Vec<&str> {
    articles.iter().map(|a| a.title.as_str()).collect()
}

#[tokio::test]
async fn saves_write_only_what_changed() {
    let db = blog("m_dirty").await;
    let ada = author(&db, "Ada").await;
    let mut article = Article { title: "Hello".into(), author_id: ada.id.unwrap(), ..Default::default() };
    assert!(article.is_new_record() && article.has_changes());
    article.save(&db).await.unwrap();

    // The database's default for a column without a value.
    assert_eq!(article.status.as_deref(), Some("draft"));
    assert_eq!(article.body, None);
    assert!(article.was_new_record() && !article.is_new_record() && !article.has_changes());
    assert_eq!(article.saved_change_to("title"), Some(Change { attribute: "title", from: Value::Null, to: "Hello".into() }));

    // A record that was loaded earlier doesn't undo what others did in the meantime.
    let mut stale = Article::find(&db, article.id.unwrap()).await.unwrap();
    assert!(!stale.has_changes(), "{:?}", stale.changes());
    article.update_columns(&db, &[("views", 7.into()), ("featured", true.into())]).await.unwrap();
    assert!(!article.has_changes());
    stale.title = "Bye".into();
    assert_eq!(names(&stale.changes()), ["title"]);
    assert_eq!(stale.attribute_was("title"), Some("Hello".into()));
    stale.save(&db).await.unwrap();
    assert_eq!(names(&stale.saved_changes()), ["title", "updated_at"]);
    assert!(!stale.was_new_record());
    article.reload(&db).await.unwrap();
    assert_eq!((article.title.as_str(), article.views, article.featured), ("Bye", 7, true));

    // Nothing to save: `updated_at` stays, and so does the row.
    let before = article.updated_at;
    article.save(&db).await.unwrap();
    assert_eq!((article.updated_at, article.saved_changes()), (before, vec![]));

    // Values can be cleared, and changes undone.
    article.body = Some(String::new());
    article.save(&db).await.unwrap();
    assert_eq!(Article::find(&db, article.id.unwrap()).await.unwrap().body.as_deref(), Some(""));
    article.body = None;
    article.save(&db).await.unwrap();
    assert_eq!(Article::find(&db, article.id.unwrap()).await.unwrap().body, None);
    article.title = "Oops".into();
    article.restore_attributes().unwrap();
    assert_eq!(article.title, "Bye");

    // Atomic changes leave unsaved ones alone.
    article.title = "Later".into();
    Article::where_eq("id", article.id.clone()).update_all(&db, &[("views", 10.into())]).await.unwrap();
    article.increment(&db, "views", 5).await.unwrap();
    assert_eq!((article.views, names(&article.changes())), (15, vec!["title"]));
    article.toggle(&db, "featured").await.unwrap();
    assert!(!article.featured && !article.has_changes(), "toggle saves the record");

    let copy = article.dup();
    assert!(copy.is_new_record() && copy.id.is_none() && copy.title == "Later");
    assert_eq!(copy.created_at, DateTime::<Utc>::default());

    // A partial record knows which columns it doesn't have.
    let mut partial = Article::query().select("id, title, author_id, views, created_at, updated_at").first(&db).await.unwrap().unwrap();
    assert!(!partial.has_changes(), "{:?}", partial.changes());
    partial.title = "Partial".into();
    partial.save(&db).await.unwrap();
    assert_eq!(names(&partial.saved_changes()), ["title", "updated_at"]);
    let measured = Article::query().select("articles.*, LENGTH(title) AS title_length").first(&db).await.unwrap().unwrap();
    assert_eq!(measured.title_length, Some(7));
}

#[tokio::test]
async fn associations_as_queries_and_preloaded() {
    let db = blog("m_assoc").await;
    let (ada, bob) = (author(&db, "Ada").await, author(&db, "Bob").await);
    let first = article(&db, &ada, "First").await;
    let second = article(&db, &ada, "Second").await;
    article(&db, &bob, "Third").await;
    comment(&db, &first, Some(&bob), "one").await;
    comment(&db, &first, None, "two").await;
    comment(&db, &second, Some(&ada), "three").await;
    Profile::create(&db, Profile { bio: "Countess".into(), author_id: ada.id.unwrap(), ..Default::default() }).await.unwrap();
    first.pictures().create(&db, Picture { url: "/a.png".into(), ..Default::default() }).await.unwrap();

    // One record at a time.
    assert_eq!(ada.articles().order("title DESC").pluck::<String>(&db, "title").await.unwrap(), ["Second", "First"]);
    assert_eq!(first.author(&db).await.unwrap().name, "Ada");
    assert_eq!(ada.profile(&db).await.unwrap().unwrap().bio, "Countess");
    assert!(bob.profile(&db).await.unwrap().is_none());
    let comments = first.comments().all(&db).await.unwrap();
    assert_eq!(comments[0].author(&db).await.unwrap().unwrap().name, "Bob");
    assert!(comments[1].author(&db).await.unwrap().is_none());
    assert_eq!(ada.comments().order("comments.id").pluck::<String>(&db, "comments.body").await.unwrap(), ["one", "two", "three"]);
    let picture = first.pictures().first(&db).await.unwrap().unwrap();
    assert_eq!((picture.imageable_type.as_str(), Some(picture.imageable_id)), ("Article", *first.id));
    assert_eq!(second.pictures().count(&db).await.unwrap(), 0);
    assert_eq!(Author::default().articles().count(&db).await.unwrap(), 0, "a new record has no associated ones");

    // Many at once.
    let authors = Author::query().order("name").includes("articles.comments.author, profile, comments").all(&db).await.unwrap();
    let articles = authors[0].articles.get().unwrap();
    assert_eq!(articles.len(), 2);
    let comments = articles[0].comments.get().unwrap();
    assert_eq!(comments.iter().map(|c| c.body.as_str()).collect::<Vec<_>>(), ["one", "two"]);
    assert_eq!(comments[0].author.get().unwrap().unwrap().name, "Bob");
    assert!(comments[1].author.get().unwrap().is_none());
    assert_eq!(authors[0].comments.get().unwrap().len(), 3);
    assert_eq!(authors[0].profile.required().unwrap().bio, "Countess");
    assert!(authors[1].profile.get().unwrap().is_none());
    assert!(authors[1].articles.get().unwrap()[0].comments.get().unwrap().is_empty());

    let mut record = Article::find(&db, first.id.unwrap()).await.unwrap();
    assert!(record.comments.get().unwrap_err().to_string().contains("not loaded"));
    record.load(&db, "comments, author").await.unwrap();
    assert_eq!((record.comments.get().unwrap().len(), record.author.required().unwrap().name.as_str()), (2, "Ada"));
    assert!(record.load(&db, "nothing").await.unwrap_err().to_string().contains("has no association `nothing`; it has: author, comments"));

    // In conditions.
    let by_bob = Article::query().joins("comments.author").where_eq("authors.name", "Bob");
    assert_eq!(titles(&by_bob.all(&db).await.unwrap()), ["First"]);
    let quiet = Article::query().where_missing("comments").all(&db).await.unwrap();
    assert_eq!(titles(&quiet), ["Third"]);
    let discussed = Article::query().where_associated("comments").order("id").all(&db).await.unwrap();
    assert_eq!(titles(&discussed), ["First", "Second"]);
    let illustrated = Article::query().joins("pictures").all(&db).await.unwrap();
    assert_eq!(titles(&illustrated), ["First"]);
    let counts: Vec<(String, i64)> = Author::query()
        .left_joins("comments")
        .group("authors.id, authors.name")
        .order("authors.name")
        .pluck(&db, "authors.name, COUNT(comments.id)")
        .await
        .unwrap();
    assert_eq!(counts, [("Ada".to_string(), 3), ("Bob".into(), 0)]);
}

#[tokio::test]
async fn many_to_many() {
    let db = blog("m_habtm").await;
    let ada = author(&db, "Ada").await;
    let (first, second) = (article(&db, &ada, "First").await, article(&db, &ada, "Second").await);
    let rust = first.tags().create(&db, Tag { name: "rust".into(), ..Default::default() }).await.unwrap();
    let mut web = Tag { name: "web".into(), ..Default::default() };
    second.tags().add(&db, &mut web).await.unwrap();
    second.tags().add(&db, &mut rust.clone()).await.unwrap();
    second.tags().add(&db, &mut web).await.unwrap(); // Once is enough.

    let names = |article: &Article| article.tags().order("name");
    assert_eq!(names(&second).pluck::<String>(&db, "name").await.unwrap(), ["rust", "web"]);
    assert_eq!(rust.articles().count(&db).await.unwrap(), 2);
    let tagged = Article::query().includes("tags").order("id").all(&db).await.unwrap();
    assert_eq!(tagged.iter().map(|a| a.tags.get().unwrap().len()).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(Article::query().joins("tags").where_eq("tags.name", "web").count(&db).await.unwrap(), 1);

    // Deleting through the collection would take the tags from everybody.
    assert!(first.tags().delete_all(&db).await.unwrap_err().to_string().contains("use `clear`"));
    second.tags().remove(&db, &mut web).await.unwrap();
    assert_eq!(names(&second).pluck::<String>(&db, "name").await.unwrap(), ["rust"]);

    // As a form with checkboxes sends it.
    let mut second = second;
    let ids = json!(["", web.id, rust.id.unwrap().to_string()]);
    second.update(&db, &Params::from_value(json!({ "title": "Tagged", "tag_ids": ids }))).await.unwrap();
    assert_eq!((second.title.as_str(), names(&second).count(&db).await.unwrap()), ("Tagged", 2));
    second.tags.set_ids([web.id.clone()]);
    second.save(&db).await.unwrap();
    assert_eq!(names(&second).pluck::<String>(&db, "name").await.unwrap(), ["web"]);

    second.destroy(&db).await.unwrap();
    assert_eq!(Tag::count(&db).await.unwrap(), 2, "the tags stay");
    assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM articles_tags", &[]).await.unwrap(), 1);
}

#[tokio::test]
async fn records_saved_together() {
    let db = blog("m_nested").await;
    let mut ada = Author { name: " Ada   Lovelace ".into(), ..Default::default() };
    ada.articles.push(Article { title: "Notes".into(), ..Default::default() });
    ada.articles.push(Article { title: "".into(), ..Default::default() });
    ada.profile = Profile { bio: "Countess".into(), ..Default::default() }.into();
    let error = ada.save(&db).await.unwrap_err();
    assert_eq!(error.validation_errors().unwrap().full_messages(), ["Articles title can't be blank"]);
    assert_eq!(Author::count(&db).await.unwrap(), 0);

    ada.articles.get_mut().unwrap()[1].title = "Sketch".into();
    ada.save(&db).await.unwrap();
    assert_eq!((ada.name.as_str(), ada.articles_count), ("Ada Lovelace", 2));
    assert_eq!(ada.articles.get().unwrap()[0].author_id, ada.id.unwrap());
    assert_eq!(ada.profile(&db).await.unwrap().unwrap().bio, "Countess");
    assert!(!ada.has_changes());

    // A parent that isn't saved yet.
    let mut comment = Comment { body: "Nice".into(), ..Default::default() };
    comment.article = Article { title: "New".into(), author: ada.clone().into(), ..Default::default() }.into();
    comment.save(&db).await.unwrap();
    assert_eq!(comment.article(&db).await.unwrap().author_id, ada.id.unwrap());
    assert_eq!(ada.articles().count(&db).await.unwrap(), 3);

    // Parents have to exist, unless they are optional.
    let error = Comment { body: "?".into(), article_id: 99, ..Default::default() }.save(&db).await.unwrap_err();
    assert_eq!(error.validation_errors().unwrap().full_messages(), ["Article must exist"]);
    comment.article_id = 98;
    assert!(comment.save(&db).await.is_err());
    comment.restore_attributes().unwrap();
    for wrong in ["", "that one", "99"] {
        let form = Params::from_value(json!({ "article_id": wrong }));
        for mut comment in [Comment { body: "?".into(), ..Default::default() }, comment.clone()] {
            let error = comment.update(&db, &form).await.unwrap_err();
            assert_eq!(error.validation_errors().unwrap().full_messages(), ["Article must exist"], "{wrong}");
        }
    }
    let mut other = Comment::new_from(&Params::from_value(json!({ "body": "?", "article_id": "" }))).unwrap();
    other.article = Article { title: "Its own".into(), author: ada.clone().into(), ..Default::default() }.into();
    other.save(&db).await.unwrap();
    other.article(&db).await.unwrap().destroy(&db).await.unwrap();

    // Nested attributes, as a form with `fields_for` sends them.
    let mut ada = Author::find(&db, ada.id.unwrap()).await.unwrap();
    let ids = ada.articles().order("id").ids(&db).await.unwrap();
    let params = json!({
        "name": "Ada",
        "articles_attributes": {
            "0": { "id": ids[0].to_string(), "title": "Notes, revised" },
            "1": { "id": ids[1].to_string(), "_destroy": "1" },
            "2": { "title": "Fresh" },
            "3": { "title": "" },
        },
        "profile_attributes": { "bio": "Mathematician" },
    });
    ada.update(&db, &Params::from_value(params)).await.unwrap();
    assert_eq!(titles(&ada.articles().order("title").all(&db).await.unwrap()), ["Fresh", "New", "Notes, revised"]);
    assert_eq!(ada.articles.get().unwrap().len(), 3);
    assert_eq!((ada.articles_count, Profile::count(&db).await.unwrap()), (3, 1));
    assert_eq!(ada.profile(&db).await.unwrap().unwrap().bio, "Mathematician");
    let foreign = json!({ "articles_attributes": [{ "id": 12345, "title": "Not hers" }] });
    assert!(matches!(ada.update(&db, &Params::from_value(foreign)).await, Err(Error::RecordNotFound(_))));

    // Records are created in the order of the form, whatever the numbers of its fields are.
    let form: String = (0..12).map(|i| format!("&articles_attributes[{}][title]=Part {i}", 12 - i)).collect();
    let mut grace = Author { name: "Grace".into(), ..Default::default() };
    grace.update(&db, &Params::parse_query(&form)).await.unwrap();
    let parts: Vec<String> = grace.articles().order("id").pluck(&db, "title").await.unwrap();
    assert_eq!(parts, (0..12).map(|i| format!("Part {i}")).collect::<Vec<_>>());

    // A new `has_one` takes the place of the old one.
    let mut ada = Author::find(&db, ada.id.unwrap()).await.unwrap();
    ada.profile = Profile { bio: "Programmer".into(), ..Default::default() }.into();
    ada.save(&db).await.unwrap();
    assert_eq!(Profile::query().pluck::<String>(&db, "bio").await.unwrap(), ["Programmer"]);
    ada.update(&db, &Params::from_value(json!({ "profile_attributes": { "_destroy": true } }))).await.unwrap();
    assert_eq!(Profile::count(&db).await.unwrap(), 0);
}

#[tokio::test]
async fn counters_touching_and_dependents() {
    let db = blog("m_counters").await;
    let (ada, bob) = (author(&db, "Ada").await, author(&db, "Bob").await);
    let count = async |who: &Author| Author::find(&db, who.id.unwrap()).await.unwrap().articles_count;
    let mut first = article(&db, &ada, "First").await;
    let second = article(&db, &ada, "Second").await;
    assert_eq!((count(&ada).await, count(&bob).await), (2, 0));

    // Moving on takes the count along, and touches both.
    let long_ago = now() - 5.days();
    Author::query().update_all(&db, &[("updated_at", long_ago.into())]).await.unwrap();
    first.author_id = bob.id.unwrap();
    first.save(&db).await.unwrap();
    assert_eq!((count(&ada).await, count(&bob).await), (1, 1));
    assert_eq!(Author::query().where_gt("updated_at", long_ago + 1.days()).count(&db).await.unwrap(), 2);
    first.touch(&db).await.unwrap();
    assert!(!first.has_changes());

    // The parent never writes its counter, whatever it believes the number to be.
    let mut stale = ada.clone();
    stale.articles_count = 40;
    stale.name = "Ada L.".into();
    stale.save(&db).await.unwrap();
    assert_eq!(count(&ada).await, 1);
    Author::query().update_all(&db, &[("articles_count", 9.into())]).await.unwrap();
    Author::reset_counters(&db, ada.id.unwrap(), &["articles"]).await.unwrap();
    assert_eq!((count(&ada).await, count(&bob).await), (1, 9));
    assert!(Author::reset_counters(&db, 1, &["profile"]).await.is_err());

    // Destroying goes on to whatever depends on the record.
    comment(&db, &second, None, "gone soon").await;
    second.pictures().create(&db, Picture { url: "/b.png".into(), ..Default::default() }).await.unwrap();
    second.destroy(&db).await.unwrap();
    assert_eq!((count(&ada).await, Comment::count(&db).await.unwrap(), Picture::count(&db).await.unwrap()), (0, 0, 0));
    Profile::create(&db, Profile { bio: "?".into(), author_id: bob.id.unwrap(), ..Default::default() }).await.unwrap();
    bob.destroy(&db).await.unwrap();
    assert_eq!((Article::count(&db).await.unwrap(), Profile::count(&db).await.unwrap()), (0, 0));
    assert!(matches!(bob.clone().reload(&db).await, Err(Error::RecordNotFound(_))));
    bob.destroy(&db).await.unwrap(); // Somebody was faster: no reason to fail.
}

#[tokio::test]
async fn what_is_left_out_for_a_while() {
    let db = blog("m_left_out").await;
    let ada = author(&db, "Ada").await;
    let long_ago = now() - 5.days();
    // Whether the author was touched since the last question.
    let was_touched = async || {
        let was_touched = Author::query().where_gt("updated_at", long_ago + 1.days()).exists(&db).await.unwrap();
        Author::query().update_all(&db, &[("updated_at", long_ago.into())]).await.unwrap();
        was_touched
    };
    assert!(was_touched().await, "it's new");

    // Nobody touches the author, but the articles are counted all the same.
    let mut first = Author::no_touching(article(&db, &ada, "First")).await;
    assert!(!was_touched().await);
    noolara::record::no_touching(async {
        first.touch(&db).await.unwrap();
        Comment::no_touching(async { ada.clone().touch(&db).await.unwrap() }).await;
    })
    .await;
    assert!(!was_touched().await);
    Comment::no_touching(async { first.touch(&db).await.unwrap() }).await;
    assert!(was_touched().await, "that was about others");
    assert_eq!(Author::find(&db, 1).await.unwrap().articles_count, 1);

    // Tags are neither saved nor checked, and everything else is.
    let mut unsaved = Tag::suppress(async {
        let mut tag = Tag::create(&db, Tag::default()).await.unwrap();
        tag.save(&db).await.unwrap();
        tag.save_without_validation(&db).await.unwrap();
        first.title = "Changed".into();
        first.tags.push(Tag { name: "rust".into(), ..Default::default() });
        first.save(&db).await.unwrap();
        tag
    })
    .await;
    assert!(unsaved.is_new_record() && unsaved.id.is_none());
    assert_eq!((Tag::count(&db).await.unwrap(), Article::find(&db, 1).await.unwrap().title), (0, "Changed".to_string()));
    assert!(matches!(unsaved.save(&db).await, Err(Error::RecordInvalid(_))), "that is over");
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Category {
    pub id: Id,
    pub name: String,
    pub parent_id: Option<i64>,
    pub parent: BelongsTo<Category>,
    #[has_many(foreign_key = "parent_id", dependent = "nullify")]
    pub children: HasMany<Category>,
    #[has_many(dependent = "restrict")]
    pub products: HasMany<Product>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Product {
    pub id: Id<Uuid>,
    #[validates(presence)]
    pub name: String,
    #[validates(uniqueness)]
    pub sku: String,
    pub price: i64,
    pub category_id: Option<i64>,
    pub category: BelongsTo<Category>,
    pub lock_version: i32,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Country {
    #[model(primary_key)]
    pub code: Id<String>,
    pub name: String,
    #[has_many(foreign_key = "country_code")]
    pub cities: HasMany<City>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct City {
    pub id: Id,
    pub name: String,
    pub country_code: String,
    #[belongs_to(foreign_key = "country_code")]
    pub country: BelongsTo<Country>,
}

/// Three models that share the table `vehicles`.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Vehicle {
    pub id: Id,
    pub r#type: String,
    pub name: String,
}
#[derive(Model, Debug, Clone, Default, Serialize)]
#[model(table = "vehicles", sti = "Car")]
pub struct Car {
    pub id: Id,
    pub r#type: String,
    pub name: String,
}
#[derive(Model, Debug, Clone, Default, Serialize)]
#[model(table = "vehicles", sti = "Truck")]
pub struct Truck {
    pub id: Id,
    pub r#type: String,
    pub name: String,
}

/// Has a validation of every kind, and writes down which callbacks run.
#[derive(Model, Debug, Clone, Default)]
pub struct Booking {
    pub id: Id,
    #[validates(presence(message = "is needed"), length(min = 2, max = 20))]
    pub guest: String,
    #[validates(numericality(greater_than = 0, less_than_or_equal_to = 8))]
    #[validates(numericality(even, message = "come in pairs"), on = "group")]
    pub seats: i64,
    pub starts_on: Option<NaiveDate>,
    #[validates(comparison(greater_than = "starts_on"))]
    pub ends_on: Option<NaiveDate>,
    #[model(column = "is_paid")]
    pub paid: bool,
    #[validates(presence, if = "is_due")]
    #[validates(absence, unless = "is_due")]
    pub receipt: Option<String>,
    #[validates(format(with = "^[A-Z]{3}$"), exclusion(in = ["XXX"]), allow_blank)]
    #[normalizes(strip, upcase)]
    pub code: String,
    #[validates(inclusion(in = ["phone", "web"]))]
    pub source: Option<String>,
    #[model(readonly)]
    pub origin: Option<String>,
    #[model(protected)]
    pub discount: i64,
    #[model(attribute)]
    #[validates(acceptance)]
    pub terms: Option<bool>,
    #[validates(confirmation)]
    pub contact: Option<String>,
    #[model(attribute)]
    pub contact_confirmation: Option<String>,
    #[model(skip)]
    pub log: Arc<Mutex<Vec<String>>>,
}

impl Booking {
    fn is_due(&self) -> bool {
        self.paid
    }

    fn note(&self, what: &str) {
        self.log.lock().unwrap().push(what.to_string());
    }

    fn notes(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    /// The callback of this name fails for guests called like it.
    fn step(&self, what: &str) -> Result<()> {
        self.note(what);
        if self.guest == what { Err(Error::msg(format!("no {what}"))) } else { Ok(()) }
    }
}

impl Model for Category {}
impl Model for Product {}
impl Model for Country {}
impl Model for City {}
impl Model for Vehicle {}
impl Model for Car {}
impl Model for Truck {}

impl Model for Booking {
    fn before_validation(&mut self) {
        self.note("before_validation");
    }
    fn validate(&self, errors: &mut Errors) {
        self.note(errors.context());
        if self.guest == "Nobody" {
            errors.add("base", "Somebody has to come");
        }
    }
    async fn validate_with_db(&self, db: &Db, errors: &mut Errors) -> Result<()> {
        if Booking::where_eq("source", "closed").exists(db).await? {
            errors.add("base", "We are closed");
        }
        Ok(())
    }
    fn after_validation(&mut self, errors: &mut Errors) {
        self.note(if errors.is_empty() { "valid" } else { "invalid" });
    }
    async fn before_save(&mut self, _db: &Db) -> Result<()> {
        self.step("before_save")
    }
    async fn before_create(&mut self, _db: &Db) -> Result<()> {
        self.step("before_create")
    }
    async fn before_update(&mut self, _db: &Db) -> Result<()> {
        self.step("before_update")
    }
    async fn after_create(&mut self, _db: &Db) -> Result<()> {
        self.step("after_create")
    }
    async fn after_update(&mut self, _db: &Db) -> Result<()> {
        self.step("after_update")
    }
    async fn after_save(&mut self, _db: &Db) -> Result<()> {
        self.step("after_save")
    }
    async fn after_touch(&mut self, _db: &Db) -> Result<()> {
        self.step("after_touch")
    }
    async fn before_destroy(&self, _db: &Db) -> Result<()> {
        self.step("before_destroy")
    }
    async fn after_destroy(&self, _db: &Db) -> Result<()> {
        self.step("after_destroy")
    }
    async fn after_create_commit(&self, _db: &Db) -> Result<()> {
        self.step("after_create_commit")
    }
    async fn after_update_commit(&self, _db: &Db) -> Result<()> {
        self.step("after_update_commit")
    }
    async fn after_destroy_commit(&self, _db: &Db) -> Result<()> {
        self.step("after_destroy_commit")
    }
    async fn after_commit(&self, db: &Db) -> Result<()> {
        assert!(!db.in_transaction());
        self.step("after_commit")
    }
    async fn after_rollback(&self, _db: &Db) -> Result<()> {
        self.step("after_rollback")
    }
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Member {
    pub id: Id,
    #[normalizes(strip, downcase)]
    pub email: String,
    #[serde(skip)]
    pub password_digest: String,
    #[model(attribute)]
    #[serde(skip)]
    #[validates(presence, on = "create")]
    #[validates(length(min = 8), confirmation, allow_blank)]
    pub password: Option<String>,
    #[model(attribute)]
    #[serde(skip)]
    pub password_confirmation: Option<String>,
}

/// Has no field for the password itself.
#[derive(Model, Debug, Clone, Default)]
#[model(table = "members")]
pub struct Account {
    pub id: Id,
    pub email: String,
    pub password_digest: Option<String>,
}

impl Model for Member {
    fn token_state(&self, purpose: &str) -> String {
        if purpose == "confirmation" { self.email.clone() } else { String::new() }
    }
}
impl Model for Account {}

struct CreateShop;
impl Migration for CreateShop {
    fn version(&self) -> &'static str {
        "1"
    }
    fn name(&self) -> &'static str {
        "CreateShop"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("categories", |t| {
            t.string("name").not_null();
            t.references("parent").foreign_key("categories");
        });
        s.create_table("products", |t| {
            t.id(ColumnType::Uuid);
            t.string("name").not_null();
            t.string("sku").not_null().unique();
            t.bigint("price").not_null().default(0);
            t.references("category").foreign_key("categories");
            t.integer("lock_version").not_null().default(0);
        });
        s.create_table("countries", |t| {
            t.primary_key("code", ColumnType::String(Some(2)));
            t.string("name").not_null();
        });
        s.create_table("cities", |t| {
            t.string("name").not_null();
            t.references("country").of_type(ColumnType::String(Some(2))).without_foreign_key().not_null();
        });
        s.rename_column("cities", "country_id", "country_code");
        s.create_table("vehicles", |t| {
            t.string("type").not_null();
            t.string("name").not_null();
        });
        s.create_table("bookings", |t| {
            t.string("guest").not_null();
            t.bigint("seats").not_null();
            t.date("starts_on");
            t.date("ends_on");
            t.boolean("is_paid").not_null().default(false);
            t.string("receipt");
            t.string("code").not_null().default("");
            t.string("source");
            t.string("origin");
            t.bigint("discount").not_null().default(0);
            t.string("contact");
        });
        s.create_table("members", |t| {
            t.string("email").not_null().unique();
            t.string("password_digest").not_null();
        });
    }
}

async fn shop(test: &str) -> Db {
    migrated(test, CreateShop).await
}

fn product(name: &str, sku: &str) -> Product {
    Product { name: name.into(), sku: sku.into(), price: 5, ..Default::default() }
}

fn booking(guest: &str) -> Booking {
    Booking { guest: guest.into(), seats: 2, ..Default::default() }
}

#[tokio::test]
async fn keys_of_other_types() {
    let db = shop("m_keys").await;
    let pen = Product::create(&db, product("Pen", "P-1")).await.unwrap();
    let id = pen.id.unwrap();
    assert_eq!(id.get_version_num(), 7, "sorted by time");
    assert_eq!(Product::find(&db, id).await.unwrap().name, "Pen");
    assert_eq!(Product::find(&db, "00000000-0000-0000-0000-000000000000".parse::<Uuid>().unwrap()).await.unwrap_err().status(), 404);
    let own = Uuid::from_u128(42);
    let ink = Product::create(&db, Product { id: own.into(), ..product("Ink", "I-1") }).await.unwrap();
    assert_eq!((ink.id.unwrap(), ink.to_param()), (own, own.to_string()));
    assert_eq!(
        Product::query().find_many(&db, [own, id]).await.unwrap().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["Ink", "Pen"]
    );
    ink.destroy(&db).await.unwrap();
    assert_eq!(Product::query().ids(&db).await.unwrap(), [id]);

    let turkey =
        Country::create(&db, Country { code: "TR".to_string().into(), name: "Türkiye".into(), ..Default::default() }).await.unwrap();
    let mut izmir = turkey.cities().create(&db, City { name: "İzmir".into(), ..Default::default() }).await.unwrap();
    assert_eq!((izmir.country_code.as_str(), izmir.country(&db).await.unwrap().name.as_str()), ("TR", "Türkiye"));
    izmir.load(&db, "country.cities").await.unwrap();
    assert_eq!(izmir.country.required().unwrap().cities.get().unwrap()[0].name, "İzmir");
    let nameless = Country::create(&db, Country { name: "?".into(), ..Default::default() }).await.unwrap_err().to_string();
    assert!(nameless.contains("code"), "{nameless}");

    // The key itself can change, too.
    let mut country = Country::find(&db, "TR").await.unwrap();
    *country.code = Some("TK".into());
    assert_eq!(country.changes().len(), 1);
    country.save(&db).await.unwrap();
    assert_eq!(Country::query().ids(&db).await.unwrap(), ["TK"]);
}

#[tokio::test]
async fn models_that_share_a_table() {
    let db = shop("m_sti").await;
    let beetle = Car::create(&db, Car { name: "Beetle".into(), ..Default::default() }).await.unwrap();
    Truck::create(&db, Truck { name: "Actros".into(), ..Default::default() }).await.unwrap();
    Car::insert_all(&db, [Car { name: "Panda".into(), ..Default::default() }]).await.unwrap();
    assert_eq!(beetle.r#type, "Car");
    let kinds: Vec<(String, String)> = Vehicle::query().order("name").pluck(&db, "type, name").await.unwrap();
    let kinds: Vec<(&str, &str)> = kinds.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    assert_eq!(kinds, [("Truck", "Actros"), ("Car", "Beetle"), ("Car", "Panda")]);
    assert_eq!((Car::count(&db).await.unwrap(), Truck::count(&db).await.unwrap(), Vehicle::count(&db).await.unwrap()), (2, 1, 3));
    let truck = Vehicle::find_by(&db, "name", "Actros").await.unwrap().unwrap();
    assert!(Car::find(&db, truck.id.unwrap()).await.is_err());
    assert_eq!(Car::unscoped().delete_all(&db).await.unwrap(), 2);
    assert_eq!(Vehicle::count(&db).await.unwrap(), 1);
}

#[tokio::test]
async fn conflicting_changes() {
    let db = shop("m_locking").await;
    let mut pen = Product::create(&db, product("Pen", "P-1")).await.unwrap();
    let mut stale = pen.clone();
    pen.price = 7;
    pen.save(&db).await.unwrap();
    pen.save(&db).await.unwrap();
    assert_eq!(pen.lock_version, 1, "only what writes counts");

    stale.price = 1;
    assert!(matches!(stale.save(&db).await, Err(Error::StaleObject("update", _))));
    assert_eq!((stale.lock_version, stale.price), (0, 1), "the record is as before");
    assert!(matches!(stale.destroy(&db).await, Err(Error::StaleObject("destroy", _))));
    stale.reload(&db).await.unwrap();
    stale.price = 8;
    stale.save(&db).await.unwrap();
    assert_eq!((stale.lock_version, Product::find(&db, *stale.id.as_ref().unwrap()).await.unwrap().price), (2, 8));

    // Locking the row for as long as the transaction takes.
    let sell = async |db: &Db| {
        let mut pen = stale.clone();
        db.transaction(|tx| async move {
            pen.lock(&tx).await?;
            pen.price -= 1;
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            pen.save(&tx).await
        })
        .await
    };
    let (a, b, c) = tokio::join!(sell(&db), sell(&db), sell(&db));
    a.and(b).and(c).unwrap();
    pen.reload(&db).await.unwrap();
    assert_eq!((pen.price, pen.lock_version), (5, 5));
}

#[tokio::test]
async fn many_rows_at_once() {
    let db = shop("m_bulk").await;
    let numbered = |range: std::ops::Range<i32>| range.map(|n| product(&format!("No {n}"), &format!("N-{n}")));
    Product::insert_all(&db, numbered(0..500)).await.unwrap();
    Product::insert_all(&db, []).await.unwrap();
    assert_eq!(Product::count(&db).await.unwrap(), 500);
    assert!(matches!(Product::insert_all(&db, numbered(499..502)).await, Err(Error::RecordNotUnique(_))));
    assert_eq!(Product::count(&db).await.unwrap(), 500, "all or nothing");
    Product::insert_all_or_ignore(&db, numbered(498..502)).await.unwrap();
    assert_eq!(Product::count(&db).await.unwrap(), 502);

    let first = Product::find_by(&db, "sku", "N-0").await.unwrap().unwrap();
    let changed = [Product { price: 99, ..product("Zero", "N-0") }, product("New", "N-1000")];
    Product::upsert_all(&db, changed, &["sku"]).await.unwrap();
    let after = Product::find_by(&db, "sku", "N-0").await.unwrap().unwrap();
    assert_eq!((after.id, after.name.as_str(), after.price), (first.id.clone(), "Zero", 99), "the row stays, its values change");
    assert_eq!(Product::count(&db).await.unwrap(), 503);
    Product::upsert_all(&db, [Product { id: first.id.clone(), ..product("By key", "N-0") }], &[]).await.unwrap();
    assert_eq!(Product::find(&db, first.id.unwrap()).await.unwrap().name, "By key");

    let raised = Product::query().where_starts_with("sku", "N-10").update_sql(&db, "price = price + ?", [1]).await.unwrap();
    assert_eq!((raised, Product::query().where_eq("price", 6).count(&db).await.unwrap()), (12, 12));
    let mut seen = 0;
    Product::query()
        .find_in_batches(&db, 200, |batch| {
            seen += batch.len();
            async { Ok(()) }
        })
        .await
        .unwrap();
    assert_eq!(seen, 503);
}

#[tokio::test]
async fn find_or_create_and_dependents() {
    let db = shop("m_find_or").await;
    let find = async |sku: &str, name: &str| Product::find_or_create_by(&db, "sku", sku, |p| p.name = name.into()).await;
    let pen = find("P-1", "Pen").await.unwrap();
    assert_eq!((pen.sku.as_str(), pen.name.as_str(), pen.was_new_record()), ("P-1", "Pen", true));
    let same = find("P-1", "Other").await.unwrap();
    assert_eq!((&same.id, same.name.as_str(), same.was_new_record()), (&pen.id, "Pen", false));
    assert!(matches!(find("P-2", "").await, Err(Error::RecordInvalid(_))));
    let (a, b) = tokio::join!(find("P-3", "A"), find("P-3", "B"));
    assert_eq!(a.unwrap().id, b.unwrap().id, "whoever is faster creates it");
    // The unique index has the last word, but says it like the validation.
    let mut copy = product("Copy", "P-1");
    assert_eq!(
        copy.save_without_validation(&db).await.unwrap_err().validation_errors().unwrap().full_messages(),
        ["Sku has already been taken"]
    );

    let tools = Category::create(&db, Category { name: "Tools".into(), ..Default::default() }).await.unwrap();
    let pens = tools.children().create(&db, Category { name: "Pens".into(), ..Default::default() }).await.unwrap();
    pens.products().create(&db, product("Quill", "Q-1")).await.unwrap();
    assert_eq!(pens.parent(&db).await.unwrap().unwrap().name, "Tools");
    let reason = "Cannot delete record because dependent products exist";
    assert!(matches!(pens.destroy(&db).await, Err(Error::RecordNotDestroyed(m)) if m == reason));
    tools.destroy(&db).await.unwrap();
    assert_eq!(Category::find(&db, pens.id.unwrap()).await.unwrap().parent_id, None);
    let tree = Category::query().includes("children, parent.products").all(&db).await.unwrap();
    assert!(tree[0].children.get().unwrap().is_empty() && tree[0].parent.get().unwrap().is_none());
}

#[tokio::test]
async fn callbacks_in_order() {
    let db = shop("m_callbacks").await;
    let mut ada = booking("Ada");
    ada.save(&db).await.unwrap();
    let created = "before_validation create valid before_save before_create after_create after_save after_create_commit after_commit";
    assert_eq!(ada.notes().join(" "), created);
    ada.seats = 4;
    ada.save(&db).await.unwrap();
    let updated = "before_validation update valid before_save before_update after_update after_save after_update_commit after_commit";
    assert_eq!(ada.notes().join(" "), updated);
    assert_eq!(ada.saved_change_to("seats").unwrap().to, Value::Int(4));
    ada.touch(&db).await.unwrap();
    ada.update_column(&db, "seats", 2).await.unwrap();
    assert_eq!(ada.notes().join(" "), "after_touch after_update_commit after_commit");
    assert_eq!(ada.saved_changes(), [], "that was the last save");

    // In a transaction, the last ones wait until it is committed.
    let mut bob = booking("Bob");
    db.transaction(|tx| {
        let bob = &mut bob;
        async move {
            bob.save(&tx).await?;
            assert!(!bob.notes().join(" ").contains("commit"));
            tx.transaction(|inner| async move { bob.touch(&inner).await }).await
        }
    })
    .await
    .unwrap();
    assert_eq!(bob.notes().join(" "), "after_touch after_create_commit after_commit");
    let undone: Result<()> = db
        .transaction(|tx| {
            let mut bob = bob.clone();
            async move {
                bob.seats = 6;
                bob.save(&tx).await?;
                Err(Error::msg("changed my mind"))
            }
        })
        .await;
    assert!(undone.is_err());
    let steps = bob.notes().join(" ");
    assert!(steps.ends_with("after_save after_rollback") && !steps.contains("commit"), "{steps}");

    // An error stops everything and leaves the record as it was.
    for step in ["before_save", "before_create", "after_create", "after_save"] {
        let mut guest = booking(step);
        assert_eq!(guest.save(&db).await.unwrap_err().to_string(), format!("no {step}"));
        assert!(guest.is_new_record() && guest.id.is_none(), "{step}");
        let last = if step.starts_with("before") { step } else { "after_rollback" };
        assert_eq!(guest.notes().last().map(String::as_str), Some(last));
    }
    assert_eq!(Booking::count(&db).await.unwrap(), 2);
    // Except after the commit: it is saved then.
    let mut late = booking("after_commit");
    assert!(matches!(late.save(&db).await, Err(Error::AfterCommit(_))));
    assert!(late.is_persisted() && Booking::count(&db).await.unwrap() == 3);

    let blocked = Booking::create(&db, booking("before_destroy")).await.unwrap();
    assert!(matches!(blocked.destroy(&db).await, Err(Error::RecordNotDestroyed(m)) if m == "no before_destroy"));
    ada.notes();
    ada.destroy(&db).await.unwrap();
    assert_eq!(ada.notes().join(" "), "before_destroy after_destroy after_destroy_commit after_commit");
    assert!(!Booking::exists(&db, ada.id.unwrap()).await.unwrap());
}

/// Whoever hears about a record after the transaction hears about it once.
#[tokio::test]
async fn one_callback_for_each_record() {
    let db = shop("m_one_callback").await;
    let steps = |all: Vec<String>| {
        all.into_iter().filter(|step| step.contains("commit") || step.contains("rollback")).collect::<Vec<_>>().join(" ")
    };
    let mut ada = booking("Ada");
    db.transaction(|tx| {
        let ada = &mut ada;
        async move {
            ada.save(&tx).await?;
            ada.seats = 3;
            ada.save(&tx).await?;
            // Another copy, which shares the notes.
            let mut copy = Booking::find(&tx, ada.id.required()?).await?;
            copy.log = ada.log.clone();
            copy.seats = 4;
            copy.save(&tx).await?;
            // What a part has done that was undone is something else.
            let undone: Result<()> = tx
                .transaction(|inner| async move {
                    copy.seats = 5;
                    copy.save(&inner).await?;
                    Err(Error::msg("only this"))
                })
                .await;
            assert!(undone.is_err() && ada.notes().ends_with(&["after_rollback".to_string()]));
            Ok(())
        }
    })
    .await
    .unwrap();
    assert_eq!(steps(ada.notes()), "after_create_commit after_commit");

    // Whatever has happened to it before, now it's gone.
    let mut eve = booking("Eve");
    db.transaction(|tx| {
        let eve = &mut eve;
        async move {
            eve.save(&tx).await?;
            let mut copy = eve.clone();
            eve.destroy(&tx).await?;
            assert!(matches!(copy.save(&tx).await, Err(Error::RecordNotFound(_))));
            Ok(())
        }
    })
    .await
    .unwrap();
    assert_eq!(steps(eve.notes()), "after_destroy_commit after_commit");

    // Destroying can be undone as well.
    let failed = db
        .transaction(|tx| {
            let ada = &ada;
            async move {
                ada.destroy(&tx).await?;
                Err::<(), _>(Error::msg("no"))
            }
        })
        .await;
    assert!(failed.is_err());
    assert_eq!(steps(ada.notes()), "after_rollback");
    assert!(Booking::exists(&db, ada.id.unwrap()).await.unwrap());

    // Something that isn't about a record.
    let (heard, outside) = (Arc::new(Mutex::new(Vec::new())), db.clone());
    for fails in [true, false] {
        let heard = heard.clone();
        let done = db.transaction(|tx| async move {
            let (a, b) = (heard.clone(), heard);
            tx.after_commit(async move |_| {
                a.lock().unwrap().push("kept");
                Ok(())
            })
            .await?;
            tx.after_rollback(async move |db| {
                assert!(!db.in_transaction());
                b.lock().unwrap().push("undone");
                Err(Error::msg("this doesn't matter anymore"))
            });
            if fails { Err(Error::msg("no")) } else { Ok(()) }
        });
        assert_eq!(done.await.map_err(|e| e.to_string()), if fails { Err("no".to_string()) } else { Ok(()) });
    }
    outside.after_rollback(async |_| panic!("there is nothing to undo"));
    assert_eq!(*heard.lock().unwrap(), ["undone", "kept"]);
}

#[tokio::test]
async fn records_that_are_locked() {
    let db = shop("m_with_lock").await;
    let pen = Product::create(&db, product("Pen", "P-1")).await.unwrap();
    let sell = async || {
        let sold = pen.clone().with_lock(&db, |mut pen, tx| async move {
            assert!(tx.in_transaction());
            pen.price += 1;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            pen.save(&tx).await?;
            Ok(pen.price)
        });
        sold.await.unwrap()
    };
    let (a, b, c) = tokio::join!(sell(), sell(), sell());
    let mut prices = [a, b, c].map(|price| price - pen.price);
    prices.sort();
    assert_eq!(prices, [1, 2, 3]);
    let refused: Result<()> = pen.clone().with_lock(&db, |_, _| async { Err(Error::msg("no")) }).await;
    assert_eq!(refused.unwrap_err().to_string(), "no");
    pen.delete(&db).await.unwrap();
    assert!(matches!(pen.with_lock(&db, |_, _| async { Ok(()) }).await, Err(Error::RecordNotFound(_))));
}

#[tokio::test]
async fn validations_and_their_contexts() {
    let db = shop("m_validations").await;
    let messages = async |mut b: Booking| b.validate_record(&db).await.unwrap().full_messages();
    assert_eq!(messages(booking("Ada")).await, [""; 0]);
    assert_eq!(messages(booking("")).await, ["Guest is needed", "Guest is too short (minimum is 2 characters)"]);
    assert_eq!(messages(booking("Nobody")).await, ["Somebody has to come"]);
    assert_eq!(messages(Booking { seats: 9, ..booking("Ada") }).await, ["Seats must be less than or equal to 8"]);
    let day = |d| NaiveDate::from_ymd_opt(2026, 5, d);
    assert_eq!(
        messages(Booking { starts_on: day(5), ends_on: day(5), ..booking("Ada") }).await,
        ["Ends on must be greater than 2026-05-05"]
    );
    assert_eq!(messages(Booking { starts_on: day(5), ends_on: day(6), ..booking("Ada") }).await, [""; 0]);
    assert_eq!(messages(Booking { paid: true, ..booking("Ada") }).await, ["Receipt can't be blank"]);
    assert_eq!(messages(Booking { receipt: Some("no 5".into()), ..booking("Ada") }).await, ["Receipt must be blank"]);
    assert_eq!(messages(Booking { code: " abc ".into(), ..booking("Ada") }).await, [""; 0]);
    assert_eq!(messages(Booking { code: "xxx".into(), ..booking("Ada") }).await, ["Code is reserved"]);
    assert_eq!(messages(Booking { code: "a1".into(), ..booking("Ada") }).await, ["Code is invalid"]);
    assert_eq!(messages(Booking { source: Some("fax".into()), ..booking("Ada") }).await, ["Source is not included in the list"]);
    assert_eq!(messages(Booking { terms: Some(false), ..booking("Ada") }).await, ["Terms must be accepted"]);
    let contact =
        |again: Option<&str>| Booking { contact: Some("a".into()), contact_confirmation: again.map(String::from), ..booking("Ada") };
    assert_eq!(messages(contact(None)).await, [""; 0]);
    assert_eq!(messages(contact(Some("b"))).await, ["Contact confirmation doesn't match Contact"]);

    let mut group = Booking { seats: 3, ..booking("Ada") };
    assert_eq!(group.save_in(&db, "group").await.unwrap_err().validation_errors().unwrap().full_messages(), ["Seats come in pairs"]);
    group.save(&db).await.unwrap();

    // From request parameters: only what may be set, and as the type it has.
    let form = |values: serde_json::Value| Params::from_value(values);
    let mut odd = Booking::new_from(&form(json!({ "guest": "Eve", "seats": "many", "starts_on": "tomorrow", "code": "xxx" }))).unwrap();
    let error = odd.save(&db).await.unwrap_err();
    assert_eq!(error.validation_errors().unwrap().full_messages(), ["Seats is not a number", "Starts on is invalid", "Code is reserved"]);
    odd.assign(&form(json!({ "seats": "2", "code": "" }))).unwrap();
    assert_eq!(messages(odd.clone()).await, ["Starts on is invalid"]);
    odd.starts_on = day(5);
    odd.save(&db).await.unwrap();
    odd.assign(&form(json!({ "seats": "" }))).unwrap();
    assert_eq!(messages(odd.clone()).await, ["Seats can't be blank"]);
    odd.restore_attributes().unwrap();
    assert_eq!(messages(odd).await, [""; 0]);
    let values = json!({ "guest": "Eve", "seats": "2", "paid": "1", "receipt": "r", "discount": "100", "id": "77", "terms": "1", "starts_on": "2026-05-05", "origin": "web", "unknown": "x" });
    let mut eve = Booking::new_from(&form(values)).unwrap();
    assert!(eve.paid && eve.id.is_none() && eve.discount == 0 && eve.starts_on == day(5) && eve.terms == Some(true));
    eve.save(&db).await.unwrap();
    // Read-only columns are written once.
    eve.origin = Some("elsewhere".into());
    eve.save(&db).await.unwrap();
    eve.reload(&db).await.unwrap();
    assert_eq!((eve.origin.as_deref(), eve.paid), (Some("web"), true));
    assert!(Booking::where_eq("paid", true).exists(&db).await.unwrap_err().to_string().contains("paid") || db.dialect() == Dialect::Sqlite);
    assert_eq!(Booking::where_eq("is_paid", true).count(&db).await.unwrap(), 1);

    db.execute("UPDATE bookings SET source = 'closed'", &[]).await.unwrap();
    assert_eq!(messages(booking("Zoe")).await, ["We are closed"]);
}

#[tokio::test]
async fn tokens_and_normalized_queries() {
    let db = blog("m_tokens").await;
    let mut ada = Author { name: "Ada".into(), email: Some("  Ada@Example.COM ".into()), ..Default::default() };
    ada.save(&db).await.unwrap();
    assert_eq!((ada.email.as_deref(), ada.token.len()), (Some("ada@example.com"), 24));
    let before = ada.token.clone();
    ada.regenerate_token(&db).await.unwrap();
    assert!(ada.token != before && Author::where_eq("token", ada.token.to_uppercase()).exists(&db).await.unwrap());
    assert!(![&before, &ada.token].iter().any(|token| token.contains(char::is_uppercase)), "{before} {}", ada.token);
    assert!(Author::find_by(&db, "email", " ADA@example.com").await.unwrap().is_some(), "queries normalize as well");
    let mut again = Author { name: "Ada II".into(), email: Some("ada@example.com".into()), ..Default::default() };
    assert_eq!(again.validate_record(&db).await.unwrap().full_messages(), ["Email has already been taken"]);
    again.email = Some(" ".into());
    again.save(&db).await.unwrap();
    assert_eq!(again.email, None);
    assert!(ada.is_valid(&db).await.unwrap(), "its own email is no obstacle");
}

#[tokio::test]
async fn passwords() {
    noolara::security::password::set_min_cost(true);
    let db = shop("m_passwords").await;
    let sign_in = async |password: &str| Member::authenticate_by(&db, "email", "Ada@example.com", password).await.unwrap().is_some();
    let ada = Member { email: "ada@example.com".into(), password: Some("analytical".into()), ..Default::default() };
    let mut ada = Member::create(&db, ada).await.unwrap();
    assert!(ada.password_digest.starts_with("$argon2id$") && !ada.authenticate("Analytical"));
    assert!(sign_in("analytical").await && !sign_in("engine").await);
    assert!(Member::authenticate_by(&db, "email", "bob@example.com", "analytical").await.unwrap().is_none());

    let digest = ada.password_digest.clone();
    ada.save(&db).await.unwrap();
    assert_eq!(ada.password_digest, digest, "the same password keeps its digest");
    ada.password = Some("engine".into());
    assert_eq!(
        ada.save(&db).await.unwrap_err().validation_errors().unwrap().full_messages(),
        ["Password is too short (minimum is 8 characters)"]
    );
    let form = |values: serde_json::Value| Params::from_value(values);
    let error = ada.update(&db, &form(json!({ "password": "difference", "password_confirmation": "?" }))).await.unwrap_err();
    assert_eq!(error.validation_errors().unwrap().full_messages(), ["Password confirmation doesn't match Password"]);
    assert!(sign_in("analytical").await);
    ada.update(&db, &form(json!({ "password": "difference", "password_confirmation": "difference" }))).await.unwrap();
    assert!(sign_in("difference").await && !sign_in("analytical").await);
    ada.update(&db, &form(json!({ "email": "ada@example.com", "password": "", "password_digest": "x" }))).await.unwrap();
    assert!(sign_in("difference").await, "an empty field keeps the password");
    let nobody = Member { email: "eve@example.com".into(), ..Default::default() }.save(&db).await.unwrap_err();
    assert_eq!(nobody.validation_errors().unwrap().full_messages(), ["Password can't be blank"]);

    let mut account = Account::new_from(&form(json!({ "email": "eve@example.com", "password": "secretive" }))).unwrap();
    account.save(&db).await.unwrap();
    assert!(Account::find(&db, account.id.unwrap()).await.unwrap().authenticate("secretive"));
}

#[tokio::test]
async fn tokens_stand_for_records() {
    noolara::security::password::set_min_cost(true);
    let db = shop("m_signed_ids").await;
    let member = |email: &str| Member { email: email.into(), password: Some("analytical".into()), ..Default::default() };
    let mut ada = Member::create(&db, member("ada@example.com")).await.unwrap();
    let bob = Member::create(&db, member("bob@example.com")).await.unwrap();
    assert!(ada.signed_id("invite", None).unwrap_err().to_string().contains("app.scope"));
    let app = Application::with_config(Config::defaults(Environment::Test)).database(db.clone()).build().await.unwrap();
    let sign = async |member: &Member, purpose: &str, expires_in: Option<chrono::Duration>| {
        app.scope(async { member.signed_id(purpose, expires_in) }).await
    };
    let find = async |purpose: &str, token: &str| Member::find_signed(&db, purpose, token).await.unwrap().map(|member| member.email);

    let token = sign(&ada, "invite", None).await.unwrap();
    assert_eq!(find("invite", &token).await.as_deref(), Some("ada@example.com"));
    assert_ne!(token, sign(&bob, "invite", None).await.unwrap());
    assert_eq!(find("confirmation", &token).await, None, "made for something else");
    assert_eq!(find("invite", &format!("x{token}")).await, None);
    assert_eq!(find("invite", "").await, None);
    let same_id = Account::find_signed(&db, "invite", &token).await.unwrap();
    assert!(same_id.is_none(), "made for another model");
    assert!(sign(&member("eve@example.com"), "invite", None).await.unwrap_err().to_string().contains("isn't saved"));

    let (late, soon) = (sign(&ada, "invite", Some(-1.minutes())).await.unwrap(), sign(&ada, "invite", Some(1.minutes())).await.unwrap());
    assert_eq!((find("invite", &late).await, find("invite", &soon).await.is_some()), (None, true));

    // Those that depend on something end with it.
    let token = sign(&ada, "confirmation", None).await.unwrap();
    assert!(!token.contains("example") && find("confirmation", &token).await.is_some());
    ada.update_column(&db, "email", "ada@example.org").await.unwrap();
    assert_eq!(find("confirmation", &token).await, None);

    let reset = async |token: &str| Member::find_by_password_reset_token(&db, token).await.unwrap().is_some();
    let token = app.scope(async { ada.password_reset_token() }).await.unwrap();
    assert!(reset(&token).await && !reset(&soon).await);
    assert_eq!(find("password_reset", &token).await, None, "only works with find_by_password_reset_token");
    ada.password = Some("difference".into());
    ada.save(&db).await.unwrap();
    assert!(!reset(&token).await, "the password was changed");
    let token = sign(&ada, "invite", None).await.unwrap();
    ada.destroy(&db).await.unwrap();
    assert_eq!(find("invite", &token).await, None);
}
