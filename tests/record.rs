//! End-to-end tests for models, validations, callbacks, associations and migrations.

mod support;

use chrono::{DateTime, Utc};
use noolara::http::Params;
use noolara::prelude::*;
use noolara::record::Migrator;
use noolara::{Error, Result};

noolara::db_enum! {
    pub enum Status { Draft = "draft", Published = "published" }
}

#[derive(Model, Debug, Clone, Default, serde::Serialize)]
pub struct User {
    pub id: Option<i64>,
    #[validates(presence, email, uniqueness(case_sensitive = false))]
    pub email: String,
    #[validates(presence, length(min = 2, max = 30))]
    pub name: String,
    pub password_digest: String,
    #[validates(numericality(greater_than_or_equal_to = 0, only_integer), allow_blank)]
    pub age: Option<i64>,
    #[has_many(dependent = "delete_all")]
    pub posts: HasMany<Post>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl Model for User {
    fn before_validation(&mut self) {
        self.email = self.email.trim().to_lowercase();
    }
}

#[derive(Model, Debug, Clone, Default, serde::Serialize)]
#[model(table = "articles")]
pub struct Post {
    pub id: Option<i64>,
    #[validates(presence, length(min = 3))]
    pub title: String,
    #[validates(inclusion(in = ["draft", "published"]))]
    pub status: Status,
    pub views: i64,
    pub user_id: Option<i64>,
    pub user: BelongsTo<User>,
    #[validates(acceptance)]
    #[model(attribute)]
    pub terms: bool,
    #[model(skip)]
    pub comment_count: usize,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl Model for Post {
    fn default_scope(q: Query<Self>) -> Query<Self> {
        q.order_asc("id")
    }

    fn validate(&self, errors: &mut Errors) {
        if self.title.contains("spam") {
            errors.add("title", "looks like spam");
        }
    }

    async fn before_save(&mut self, _db: &Db) -> Result<()> {
        if self.title == "forbidden" {
            return Err(Error::msg("aborted"));
        }
        self.title = self.title.trim().to_string();
        Ok(())
    }
}

impl Post {
    fn published(q: Query<Post>) -> Query<Post> {
        q.where_eq("status", Status::Published)
    }
}

struct CreateSchema;
impl Migration for CreateSchema {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreateSchema"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("users", |t| {
            t.string("email").not_null().unique();
            t.string("name").not_null();
            t.string("password_digest").not_null().default("");
            t.integer("age");
            t.timestamps();
        });
        s.create_table("articles", |t| {
            t.string("title").not_null();
            t.string("status").not_null().default("draft");
            t.bigint("views").not_null().default(0);
            t.references("user");
            t.timestamps();
        });
    }
}

async fn setup(test: &str) -> Db {
    let db = support::database(test).await;
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateSchema)];
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    db
}

fn ok_post(title: &str) -> Post {
    Post { title: title.into(), terms: true, ..Default::default() }
}

#[tokio::test]
async fn crud_validations_and_callbacks() {
    let db = setup("crud").await;
    assert_eq!(Post::table_name(), "articles");
    assert_eq!(User::table_name(), "users");

    let mut u = User { email: "  ALI@Example.com ".into(), name: "Ali".into(), ..Default::default() };
    u.set_password("s3cret!!").unwrap();
    u.save(&db).await.unwrap();
    assert_eq!(u.id, Some(1));
    assert_eq!(u.email, "ali@example.com");
    assert!(u.created_at.is_some());
    assert!(u.authenticate("s3cret!!"));
    assert!(!u.authenticate("nope"));

    // uniqueness (case-insensitive) + format + length + numericality
    let mut dup = User { email: "ALI@example.com".into(), name: "A".into(), age: Some(-1), ..Default::default() };
    let err = dup.save(&db).await.unwrap_err();
    let errors = err.validation_errors().unwrap();
    assert_eq!(
        errors.full_messages(),
        vec!["Name is too short (minimum is 2 characters)", "Age must be greater than or equal to 0", "Email has already been taken",]
    );
    let mut bad = User { email: "bad".into(), name: "Bob".into(), ..Default::default() };
    assert_eq!(bad.validate_record(&db).await.unwrap().full_messages(), vec!["Email is invalid"]);

    // custom validation, acceptance, before_save abort
    let mut p = Post { title: "spam!".into(), ..Default::default() };
    let e = p.save(&db).await.unwrap_err();
    assert_eq!(e.validation_errors().unwrap().full_messages(), vec!["Terms must be accepted", "Title looks like spam"]);
    let mut p = ok_post("forbidden");
    assert!(p.save(&db).await.is_err());
    assert!(p.is_new_record());

    // create & update
    let mut p = ok_post("  Hello World ");
    p.user_id = u.id;
    p.save(&db).await.unwrap();
    assert_eq!(p.title, "Hello World");
    let created = p.created_at.unwrap();
    p.status = Status::Published;
    p.save(&db).await.unwrap();
    let reloaded = Post::find(&db, p.id.unwrap()).await.unwrap();
    assert_eq!(reloaded.status, Status::Published);
    assert_eq!(reloaded.created_at.unwrap().timestamp_micros(), created.timestamp_micros());
    assert_eq!(reloaded.comment_count, 0);

    // update from params with strong params
    let params = Params::parse_query("post[title]=Updated&post[views]=7&post[id]=99&post[created_at]=x");
    let permitted = params.require("post").unwrap().permit(&["title", "views", "id", "created_at"]);
    p.update(&db, &permitted).await.unwrap();
    assert_eq!(p.id, reloaded.id, "id is protected from mass assignment");
    let p2 = Post::find(&db, p.id.unwrap()).await.unwrap();
    assert_eq!((p2.title.as_str(), p2.views), ("Updated", 7));
    // Without an `Id`, a record can't remember this for its validations.
    let error = p.clone().assign(&Params::parse_query("views=abc")).unwrap_err();
    assert_eq!(error.validation_errors().unwrap().full_messages(), ["Views is not a number"]);

    // new_from + find_by + increment + update_column
    let mut p3 = Post::new_from(&Params::parse_query("title=Third&terms=1")).unwrap();
    p3.save(&db).await.unwrap();
    p3.increment(&db, "views", 5).await.unwrap();
    assert_eq!(p3.views, 5);
    p3.update_column(&db, "title", "Renamed").await.unwrap();
    assert_eq!(Post::find_by(&db, "title", "Renamed").await.unwrap().unwrap().id, p3.id);

    // not found
    assert!(matches!(Post::find(&db, 999).await, Err(Error::RecordNotFound(_))));
}

#[tokio::test]
async fn queries_and_associations() {
    let db = setup("queries").await;
    let mut u = User { email: "a@b.co".into(), name: "Ayse".into(), ..Default::default() };
    u.save(&db).await.unwrap();
    for i in 1..=12 {
        let mut p = ok_post(&format!("Post {i:02}"));
        p.views = i;
        p.status = if i % 2 == 0 { Status::Published } else { Status::Draft };
        p.user_id = if i <= 5 { u.id } else { None };
        p.save(&db).await.unwrap();
    }

    assert_eq!(Post::count(&db).await.unwrap(), 12);
    assert_eq!(Post::query().scope(Post::published).count(&db).await.unwrap(), 6);
    let top = Post::query().scope(Post::published).reorder("views DESC").limit(2).all(&db).await.unwrap();
    assert_eq!(top.iter().map(|p| p.views).collect::<Vec<_>>(), vec![12, 10]);
    assert_eq!(Post::query().where_gt("views", 10).pluck::<String>(&db, "title").await.unwrap(), vec!["Post 11", "Post 12"]);
    assert_eq!(Post::query().sum::<i64>(&db, "views").await.unwrap(), 78);
    assert_eq!(Post::query().maximum::<i64>(&db, "views").await.unwrap(), Some(12));
    assert!(Post::query().where_like("title", "%07").exists(&db).await.unwrap());
    assert_eq!(Post::last(&db).await.unwrap().unwrap().views, 12);
    assert_eq!(Post::first(&db).await.unwrap().unwrap().views, 1);
    let either = Post::where_eq("views", 1).or(Post::where_eq("views", 2)).count(&db).await.unwrap();
    assert_eq!(either, 2);
    assert_eq!(Post::query().where_null("user_id").count(&db).await.unwrap(), 7);
    let counts = Post::query().reorder("status").count_by::<Status>(&db, "status").await.unwrap();
    assert_eq!(counts, [(Status::Draft, 6), (Status::Published, 6)]);

    let page = Post::query().paginate(&db, 2, 5).await.unwrap();
    assert_eq!((page.total, page.total_pages, page.items.len()), (12, 3, 5));
    assert_eq!(page.items[0].views, 6);
    assert!(page.has_next() && page.has_prev());
    // Six have the same status, and still each is on one page only.
    let mut views = Vec::new();
    for number in 1..=3 {
        let page = Post::query().left_joins("user").distinct().reorder("status DESC").paginate(&db, number, 5).await.unwrap();
        views.extend(page.items.iter().map(|post| post.views));
    }
    assert_eq!(views, [12, 10, 8, 6, 4, 2, 11, 9, 7, 5, 3, 1]);

    // associations
    let posts = u.posts().all(&db).await.unwrap();
    assert_eq!(posts.len(), 5);
    let author = posts[0].user(&db).await.unwrap().unwrap();
    assert_eq!(author.name, "Ayse");
    let all = Post::query().includes("user").all(&db).await.unwrap();
    assert_eq!(all[0].user.get().unwrap().unwrap().name, "Ayse");
    assert!(all[11].user.get().unwrap().is_none());
    let users = User::query().includes("posts").all(&db).await.unwrap();
    assert_eq!(users[0].posts.get().unwrap().len(), 5);
    let joined = Post::query().joins("user").where_eq("users.name", "Ayse").count(&db).await.unwrap();
    assert_eq!(joined, 5);

    // batches
    let mut seen = 0;
    Post::query()
        .find_in_batches(&db, 5, |batch| {
            seen += batch.len();
            async { Ok(()) }
        })
        .await
        .unwrap();
    assert_eq!(seen, 12);

    // dependent destroy + transactions
    u.destroy(&db).await.unwrap();
    assert_eq!(Post::count(&db).await.unwrap(), 7);
    let res: Result<()> = db
        .transaction(|tx| async move {
            Post::query().delete_all(&tx).await?;
            Err(Error::msg("rollback"))
        })
        .await;
    assert!(res.is_err());
    assert_eq!(Post::count(&db).await.unwrap(), 7);
    assert_eq!(Post::query().update_all(&db, &[("views", Value::Int(0))]).await.unwrap(), 7);
    assert_eq!(Post::query().sum::<i64>(&db, "views").await.unwrap(), 0);

    let p = Post::first(&db).await.unwrap().unwrap();
    assert_eq!(p.dom_id(), format!("post_{}", p.id.unwrap()));
    assert!(p.cache_key().starts_with("articles/"));
}
