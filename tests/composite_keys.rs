//! Models whose primary key consists of several columns. Runs on every database, see
//! `support::database`.

mod support;

use noolara::Error;
use noolara::config::Environment;
use noolara::prelude::*;
use noolara::record::{Change, GlobalId, Migrator, Row};
use noolara::testing::TestClient;
use serde_json::json;
use std::collections::HashSet;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Store {
    pub id: Id,
    pub name: String,
    pub products_count: i64,
    #[has_many(dependent = "destroy")]
    pub products: HasMany<Product>,
    #[has_many(through = "products")]
    pub reviews: HasMany<Review>,
}

/// Every store has numbers of its own for what it sells.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Product {
    #[model(primary_key = "store_id, sku")]
    pub id: Id<(i64, String)>,
    pub store_id: i64,
    #[validates(presence, uniqueness(scope = "store_id"))]
    #[normalizes(upcase)]
    pub sku: String,
    pub title: String,
    pub price: Option<i64>,
    pub reviews_count: i64,
    #[belongs_to(counter_cache)]
    pub store: BelongsTo<Store>,
    #[has_many(foreign_key = "store_id,product_sku", dependent = "destroy", nested(allow_destroy))]
    pub reviews: HasMany<Review>,
    #[has_many(through = "reviews")]
    pub authors: HasMany<Author>,
    #[has_one(foreign_key = "store_id, sku", dependent = "destroy", nested)]
    pub detail: HasOne<Detail>,
    #[has_and_belongs_to_many(foreign_key = "store_id, sku")]
    pub tags: HasMany<Tag>,
    #[has_many(as = "notable", dependent = "destroy")]
    pub notes: HasMany<Note>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// It's always one of a store, even if it has lost its product.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Review {
    pub id: Id,
    pub store_id: i64,
    pub product_sku: Option<String>,
    pub author_id: Option<i64>,
    #[validates(presence)]
    pub body: String,
    #[belongs_to(foreign_key = "store_id, product_sku", counter_cache, touch, nested)]
    pub product: BelongsTo<Product>,
    pub author: BelongsTo<Author>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Author {
    pub id: Id,
    pub name: String,
    pub reviews: HasMany<Review>,
    #[has_many(through = "reviews")]
    pub products: HasMany<Product>,
}

/// Its key is that of its product.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Detail {
    #[model(primary_key = "store_id, sku")]
    pub id: Id<(i64, String)>,
    pub store_id: i64,
    pub sku: String,
    pub weight: i64,
    #[belongs_to(foreign_key = "store_id, sku")]
    pub product: BelongsTo<Product>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Tag {
    pub id: Id,
    pub name: String,
    #[has_and_belongs_to_many(association_foreign_key = "store_id, sku")]
    pub products: HasMany<Product>,
}

/// About anything, whatever its key is like.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Note {
    pub id: Id,
    pub text: String,
    pub notable_type: String,
    pub notable_id: String,
    #[belongs_to(polymorphic, touch)]
    pub notable: BelongsTo<Notable>,
}

#[derive(Polymorphic, Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Notable {
    Product(Box<Product>),
    Author(Author),
}

/// The database numbers the orders, but nobody finds one without its store.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Order {
    #[model(primary_key = "store_id, id")]
    pub key: Id<(i64, i64)>,
    pub store_id: i64,
    #[model(column = "id")]
    pub number: Option<i64>,
    pub total: i64,
    #[has_many(foreign_key = "store_id, order_id", dependent = "nullify")]
    pub lines: HasMany<Line>,
}

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Line {
    pub id: Id<Uuid>,
    pub store_id: i64,
    pub order_id: Option<i64>,
    pub quantity: i64,
    #[belongs_to(foreign_key = "store_id, order_id")]
    pub order: BelongsTo<Order>,
}

/// The application makes up a part of the key.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Reading {
    #[model(primary_key = "sensor, id")]
    pub key: Id<(String, Uuid)>,
    pub sensor: String,
    #[model(column = "id")]
    pub uuid: Uuid,
    pub value: Option<i64>,
}

impl Model for Store {}
impl Model for Product {}
impl Model for Review {}
impl Model for Author {}
impl Model for Detail {}
impl Model for Tag {}
impl Model for Note {}
impl Model for Order {}
impl Model for Line {}
impl Model for Reading {}

struct CreateStores;
impl Migration for CreateStores {
    fn version(&self) -> &'static str {
        "1"
    }
    fn name(&self) -> &'static str {
        "CreateStores"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("stores", |t| {
            t.string("name").not_null();
            t.bigint("products_count").not_null().default(0);
        });
        s.create_table("products", |t| {
            t.primary_key_on(&["store_id", "sku"]);
            t.references("store").not_null();
            t.string("sku").limit(20).not_null();
            t.string("title").not_null();
            t.bigint("price");
            t.bigint("reviews_count").not_null().default(0);
            t.timestamps();
        });
        s.create_table("authors", |t| {
            t.string("name").not_null();
        });
        s.create_table("reviews", |t| {
            t.bigint("store_id").not_null();
            t.string("product_sku").limit(20);
            t.references("author");
            t.string("body").not_null();
            t.foreign_key("products").column("store_id, product_sku").primary_key("store_id, sku");
        });
        s.create_table("details", |t| {
            t.primary_key_on(&["store_id", "sku"]);
            t.bigint("store_id").not_null();
            t.string("sku").limit(20).not_null();
            t.bigint("weight").not_null();
            t.foreign_key("products").column("store_id, sku").primary_key("store_id, sku");
        });
        s.create_table("tags", |t| {
            t.string("name").not_null();
        });
        s.create_table("products_tags", |t| {
            t.primary_key_on(&["store_id", "sku", "tag_id"]);
            t.bigint("store_id").not_null();
            t.string("sku").limit(20).not_null();
            t.references("tag").not_null();
            t.foreign_key("products").column("store_id, sku").primary_key("store_id, sku");
        });
        s.create_table("notes", |t| {
            t.string("text").not_null();
            t.references("notable").polymorphic().of_type(ColumnType::String(None)).not_null();
        });
        s.create_table("orders", |t| {
            t.bigint("store_id").not_null();
            t.bigint("total").not_null();
            t.index(&["store_id", "id"], true);
        });
        s.create_table("lines", |t| {
            t.id(ColumnType::Uuid);
            t.bigint("store_id").not_null();
            t.bigint("order_id");
            t.bigint("quantity").not_null();
            t.foreign_key("orders").column("store_id, order_id").primary_key("store_id, id");
        });
        s.create_table("readings", |t| {
            t.primary_key_on(&["sensor", "id"]);
            t.string("sensor").limit(20).not_null();
            t.uuid("id").not_null();
            t.bigint("value");
        });
    }
}

fn migrations() -> Vec<Box<dyn Migration>> {
    vec![Box::new(CreateStores)]
}

async fn stores(test: &str) -> (Db, Store, Store) {
    let db = support::database(test).await;
    Migrator::new(&db, &migrations()).migrate().await.unwrap();
    let store = async |name: &str| Store::create(&db, Store { name: name.into(), ..Default::default() }).await.unwrap();
    let (north, south) = (store("North").await, store("South").await);
    (db, north, south)
}

fn product(store: &Store, sku: &str, title: &str) -> Product {
    Product { store_id: store.id.unwrap(), sku: sku.into(), title: title.into(), ..Default::default() }
}

fn key(store: &Store, sku: &str) -> (i64, String) {
    (store.id.unwrap(), sku.to_string())
}

async fn titles(db: &Db, products: Query<Product>) -> Vec<String> {
    products.pluck(db, "title").await.unwrap()
}

#[tokio::test]
async fn records() {
    let (db, north, south) = stores("ck_records").await;
    let db = &db;
    let mut tea = product(&north, "t-1", "Tea");
    assert!(tea.is_new_record() && tea.id.is_none());
    tea.save(db).await.unwrap();
    // The key is what the fields have become.
    assert_eq!((tea.id.clone(), tea.sku.as_str()), (key(&north, "T-1").into(), "T-1"));
    assert!(!tea.is_new_record() && !tea.has_changes());
    assert_eq!(tea.to_param(), format!("{}_T-1", north.id));
    let other = Product::create(db, product(&south, "T-1", "Other tea")).await.unwrap();

    let found = Product::find(db, (north.id.unwrap(), "T-1")).await.unwrap();
    assert_eq!((found.title.as_str(), &found.id, found.store_id), ("Tea", &tea.id, north.id.unwrap()));
    assert!(Product::exists(db, (south.id.unwrap(), "T-1")).await.unwrap());
    assert!(!Product::exists(db, (south.id.unwrap(), "T-2")).await.unwrap());
    let error = Product::find(db, (south.id.unwrap(), "T-2")).await.unwrap_err();
    assert_eq!((error.status(), error.to_string().contains(&format!("{}_T-2", south.id))), (404, true), "{error}");
    let both = Product::query().find_many(db, [(south.id.unwrap(), "T-1"), (north.id.unwrap(), "T-1")]).await.unwrap();
    assert_eq!(both.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Other tea", "Tea"]);

    // The same key once more.
    let errors = Product::create(db, product(&north, "t-1", "Again")).await.unwrap_err();
    assert!(errors.to_string().contains("Sku has already been taken"), "{errors}");
    let errors = product(&north, "T-1", "Again").save_without_validation(db).await.unwrap_err();
    assert!(errors.to_string().contains("Sku has already been taken"), "{errors}");
    assert!(tea.is_valid(db).await.unwrap());

    // Only what has changed is written, to the row that it was loaded from.
    let mut copy = found.clone();
    copy.title = "Green tea".into();
    let names = |changes: Vec<Change>| changes.iter().map(|change| change.attribute).collect::<Vec<_>>();
    assert_eq!(names(copy.changes()), ["title"]);
    copy.save(db).await.unwrap();
    assert_eq!(names(copy.saved_changes()), ["title", "updated_at"]);
    tea.reload(db).await.unwrap();
    assert_eq!(
        (tea.title.as_str(), Product::find(db, other.id.required().unwrap()).await.unwrap().title.as_str()),
        ("Green tea", "Other tea")
    );

    // Another key, by one of the fields or by the whole.
    tea.sku = "t-2".into();
    assert_eq!(names(tea.changes()), ["sku"]);
    tea.save(db).await.unwrap();
    assert_eq!((&tea.id, tea.saved_change_to("sku").unwrap().from), (&key(&north, "T-2").into(), "T-1".into()));
    assert!(!Product::exists(db, key(&north, "T-1")).await.unwrap());
    *tea.id = Some(key(&south, "T-3"));
    tea.save(db).await.unwrap();
    assert_eq!((tea.store_id, tea.sku.as_str(), tea.has_changes()), (south.id.unwrap(), "T-3", false));
    assert_eq!(titles(db, Product::where_eq("store_id", south.id.unwrap()).order("sku")).await, ["Other tea", "Green tea"]);
    assert_eq!(Product::count(db).await.unwrap(), 2);

    // The key can also be all that is given.
    let given = Product { id: key(&north, "G").into(), title: "Given".into(), ..Default::default() };
    let given = Product::create(db, given).await.unwrap();
    assert_eq!((given.store_id, given.sku.as_str()), (north.id.unwrap(), "G"));

    let mut twin = given.dup();
    assert_eq!(
        (twin.is_new_record(), twin.id.is_none(), twin.store_id, twin.sku.as_str(), twin.title.as_str()),
        (true, true, 0, "", "Given")
    );
    (twin.store_id, twin.sku) = key(&south, "G");
    twin.save(db).await.unwrap();
    twin.update_column(db, "price", 5).await.unwrap();
    twin.increment(db, "price", 2).await.unwrap();
    twin.touch(db).await.unwrap();
    assert_eq!(twin.price, Some(7));
    assert_eq!(Product::query().where_not_null("price").count(db).await.unwrap(), 1);

    given.destroy(db).await.unwrap();
    assert!(Product::delete_by_id(db, (south.id.unwrap(), "G")).await.unwrap());
    assert!(!Product::delete_by_id(db, (south.id.unwrap(), "G")).await.unwrap());
    assert_eq!(titles(db, Product::query().order("title")).await, ["Green tea", "Other tea"]);
    assert_eq!(twin.reload(db).await.unwrap_err().status(), 404);

    let ids: Vec<(i64, String)> = Product::query().order("sku").ids(db).await.unwrap();
    assert_eq!(ids, [key(&south, "T-1"), key(&south, "T-3")]);
    let locked = db.transaction(|db| async move { tea.lock(&db).await.map(|()| tea.title) }).await.unwrap();
    assert_eq!(locked, "Green tea");
}

#[tokio::test]
async fn parts_that_are_made_up() {
    let (db, north, south) = stores("ck_parts").await;
    let db = &db;
    // The database numbers these.
    let order = |store: &Store, total| Order { store_id: store.id.unwrap(), total, ..Default::default() };
    let mut first = Order::create(db, order(&north, 10)).await.unwrap();
    let second = Order::create(db, order(&south, 20)).await.unwrap();
    assert!(first.number.is_some() && first.number != second.number);
    assert_eq!(first.key, (north.id.unwrap(), first.number.unwrap()));
    assert_eq!(Order::find(db, (south.id.unwrap(), second.number.unwrap())).await.unwrap().total, 20);
    assert!(!Order::exists(db, (north.id.unwrap(), second.number.unwrap())).await.unwrap());
    first.total = 11;
    first.save(db).await.unwrap();
    assert_eq!(Order::query().sum::<i64>(db, "total").await.unwrap(), 31);
    let copy = Order { store_id: north.id.unwrap(), ..first.dup() };
    assert_eq!((copy.number, copy.total), (None, 11));
    assert_eq!(Order::create(db, copy).await.unwrap().key.required().unwrap().0, north.id.unwrap());

    // And the application makes up these, unless they are given.
    let reading = |sensor: &str, value| Reading { sensor: sensor.into(), value: Some(value), ..Default::default() };
    let (warm, cold) = (Reading::create(db, reading("a", 20)).await.unwrap(), Reading::create(db, reading("a", 3)).await.unwrap());
    assert!(!warm.uuid.is_nil() && warm.uuid < cold.uuid);
    assert_eq!(warm.key, ("a".to_string(), warm.uuid));
    assert_eq!(Reading::find(db, ("a", cold.uuid)).await.unwrap().value, Some(3));
    let chosen = Uuid::from_u128(7);
    let given = Reading::create(db, Reading { uuid: chosen, ..reading("b", 1) }).await.unwrap();
    assert_eq!((given.uuid, given.to_param()), (chosen, format!("b_{chosen}")));
    Reading::insert_all(db, [reading("c", 1), reading("c", 2)]).await.unwrap();
    let uuids: Vec<Uuid> = Reading::where_eq("sensor", "c").pluck(db, "id").await.unwrap();
    assert_eq!(uuids.iter().filter(|uuid| !uuid.is_nil()).collect::<HashSet<_>>().len(), 2);
}

#[tokio::test]
async fn queries() {
    let (db, north, south) = stores("ck_queries").await;
    let db = &db;
    let (n, s) = (north.id.unwrap(), south.id.unwrap());
    let mut all = Vec::new();
    for (store, sku, title) in [(&south, "B", "4"), (&north, "C", "3"), (&north, "A", "1"), (&south, "A", "5"), (&north, "B", "2")] {
        all.push(Product { price: (sku != "C").then_some(10), ..product(store, sku, title) });
    }
    Product::insert_all(db, all).await.unwrap();

    // Any columns can be compared together, not only those of the key.
    let pairs = [(n, "A"), (s, "A"), (s, "C")];
    assert_eq!(titles(db, Product::query().where_in("store_id, sku", pairs).order("title")).await, ["1", "5"]);
    assert_eq!(titles(db, Product::query().where_in("sku, title", [("A", "1"), ("A", "2")])).await, ["1"]);
    assert_eq!(titles(db, Product::query().where_not_in("store_id,sku", pairs).order("title")).await, ["2", "3", "4"]);
    assert_eq!(titles(db, Product::where_eq("sku, store_id", ("B", s))).await, ["4"]);
    assert_eq!(titles(db, Product::query().where_not("store_id, sku", (n, "A")).order("title")).await, ["2", "3", "4", "5"]);
    assert_eq!(titles(db, Product::query().where_gt("store_id, sku", (n, "B")).order("title")).await, ["3", "4", "5"]);
    assert_eq!(titles(db, Product::query().where_between("store_id, sku", (n, "B"), (s, "A")).order("title")).await, ["2", "3", "5"]);
    let none: [(i64, &str); 0] = [];
    assert_eq!(titles(db, Product::query().where_in("store_id, sku", none)).await, [""; 0]);
    // Nothing is a value here.
    assert_eq!(titles(db, Product::where_eq("sku, price", ("C", None::<i64>))).await, ["3"]);
    assert_eq!(titles(db, Product::query().where_in("sku, price", [("C", None), ("B", Some(10))]).order("title")).await, ["2", "3", "4"]);
    assert_eq!(titles(db, Product::query().where_not("sku, price", ("C", None::<i64>)).order("title")).await, ["1", "2", "4", "5"]);
    let same = Product::query().where_in_query("store_id, sku", Product::where_eq("sku", "A").select("store_id, sku"));
    assert_eq!(titles(db, same.order("title")).await, ["1", "5"]);
    assert_eq!(titles(db, Product::query().where_in_query("store_id, sku", Product::where_eq("sku", "A"))).await.len(), 2);

    // In the order of the key, or of the one that is given.
    assert_eq!(Product::first(db).await.unwrap().unwrap().title, "1");
    assert_eq!(Product::last(db).await.unwrap().unwrap().title, "4");
    assert_eq!(Product::where_eq("store_id", s).first(db).await.unwrap().unwrap().title, "5");
    assert_eq!(titles(db, Product::query().order_desc("store_id, sku")).await, ["4", "5", "3", "2", "1"]);
    assert_eq!(titles(db, Product::query().in_order_of("store_id, sku", [(s, "A"), (n, "C")])).await, ["5", "3"]);
    let page = Product::query().paginate(db, 2, 2).await.unwrap();
    assert_eq!((page.items.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), page.total), (vec!["3", "5"], 5));

    let mut seen = Vec::new();
    Product::query()
        .find_in_batches(db, 2, |batch| {
            seen.push(batch.iter().map(|p| p.title.clone()).collect::<Vec<_>>());
            async { Ok(()) }
        })
        .await
        .unwrap();
    assert_eq!(seen, [vec!["1", "2"], vec!["3", "5"], vec!["4"]]);
    Product::query()
        .in_batches(db, 2, |batch| async move { batch.update_all(db, &[("price", 1.into())]).await.map(|_| ()) })
        .await
        .unwrap();
    assert_eq!(Product::where_eq("price", 1).count(db).await.unwrap(), 5);
    // The rows are chosen by their keys.
    assert_eq!(Product::query().order("title DESC").limit(2).update_all(db, &[("price", 2.into())]).await.unwrap(), 2);
    assert_eq!(titles(db, Product::where_eq("price", 2).order("title")).await, ["4", "5"]);
    let joined = Product::query().joins("store").filter("stores.name = ?", ["North"]);
    assert_eq!(joined.update_all(db, &[("price", 3.into())]).await.unwrap(), 3);
    assert_eq!(Product::where_eq("price", 3).count(db).await.unwrap(), 3);

    assert_eq!(Product::query().count_distinct(db, "store_id, sku").await.unwrap(), 5);
    assert_eq!(Product::query().count_distinct(db, "sku, price").await.unwrap(), 5);
    assert_eq!(Product::query().where_not("sku", "C").count_distinct(db, "store_id, price").await.unwrap(), 2);
    let kept = Product::find(db, (n, "A")).await.unwrap();
    assert_eq!(Product::query().excluding([&kept]).count(db).await.unwrap(), 4);
    assert_eq!(
        Product::query().where_in("store_id, sku", [(n, "A"), (n, "B")]).or(Product::where_eq("title", "5")).count(db).await.unwrap(),
        3
    );
    let one = Product::where_eq("store_id, sku", (n, "A"));
    assert_eq!(titles(db, one.clone().rewhere("store_id, sku", (n, "B"))).await, ["2"]);
    assert_eq!(one.unscope_where("store_id, sku").count(db).await.unwrap(), 5);
    let build = Product::where_eq("store_id, sku", (s, "Z")).first_or_build(db, Product::default()).await.unwrap();
    assert_eq!((build.is_new_record(), build.store_id, build.sku.as_str()), (true, s, "Z"));

    // Rows that are there are updated.
    Product::upsert_all(db, [product(&north, "A", "New"), product(&north, "D", "Added")], &[]).await.unwrap();
    assert_eq!(titles(db, Product::where_eq("store_id", n).order("sku")).await, ["New", "2", "3", "Added"]);
    Product::insert_all_or_ignore(db, [product(&north, "A", "Ignored")]).await.unwrap();
    assert_eq!(Product::find(db, (n, "A")).await.unwrap().title, "New");

    for (wrong, message) in [
        (Product::where_eq("store_id, sku", 5), "`store_id, sku` are 2 columns"),
        (Product::where_eq("store_id", (5, "A")), "store_id"),
        (Product::query().where_in("store_id, sku", [(1, "A", 2)]), "`store_id, sku` are 2 columns"),
    ] {
        let error = wrong.count(db).await.unwrap_err().to_string();
        assert!(error.contains(message), "{error}");
    }
}

fn named(name: &str) -> Author {
    Author { name: name.into(), ..Default::default() }
}

fn review(author: &Author, body: &str) -> Review {
    Review { author_id: *author.id, body: body.into(), ..Default::default() }
}

fn bodies(reviews: &[Review]) -> Vec<&str> {
    reviews.iter().map(|review| review.body.as_str()).collect()
}

/// How many reviews there are of each product, and what the counters say.
async fn counters(db: &Db) -> Vec<(String, i64, i64)> {
    let mut all = Vec::new();
    for product in Product::query().order("title").all(db).await.unwrap() {
        all.push((product.title.clone(), product.reviews().count(db).await.unwrap(), product.reviews_count));
    }
    all
}

#[tokio::test]
async fn children() {
    let (db, north, south) = stores("ck_children").await;
    let db = &db;
    let ada = Author::create(db, named("Ada")).await.unwrap();
    let bob = Author::create(db, named("Bob")).await.unwrap();
    let mut tea = Product::create(db, product(&north, "TEA", "A")).await.unwrap();
    let other = Product::create(db, product(&south, "TEA", "B")).await.unwrap();
    let store = Store::find(db, north.id.unwrap()).await.unwrap();
    assert_eq!((store.products_count, store.products().count(db).await.unwrap()), (1, 1));

    // From both sides.
    let good = tea.reviews().create(db, review(&ada, "Good")).await.unwrap();
    assert_eq!((good.store_id, good.product_sku.as_deref()), (north.id.unwrap(), Some("TEA")));
    assert_eq!(good.product(db).await.unwrap().unwrap().title, "A");
    let fine = Review { product: BelongsTo::of(tea.clone()), ..review(&bob, "Fine") };
    let mut fine = Review::create(db, fine).await.unwrap();
    assert_eq!((fine.store_id, fine.product_sku.as_deref()), (north.id.unwrap(), Some("TEA")));
    let bad = other.reviews().create(db, review(&ada, "Bad")).await.unwrap();
    assert_eq!(bodies(&tea.reviews().order("id").all(db).await.unwrap()), ["Good", "Fine"]);
    assert_eq!(counters(db).await, [("A".to_string(), 2, 2), ("B".to_string(), 1, 1)]);
    let lost = Review { store_id: north.id.unwrap(), product_sku: Some("NONE".into()), ..review(&ada, "Lost") };
    let error = Review::create(db, lost).await.unwrap_err();
    assert!(matches!(error, Error::RecordInvalid(_) | Error::InvalidForeignKey(_)), "{error:?}");

    // To another product, and to none. The store stays, whatever happens.
    fine.product = BelongsTo::of(other.clone());
    fine.save(db).await.unwrap();
    assert_eq!((fine.store_id, counters(db).await), (south.id.unwrap(), vec![("A".to_string(), 1, 1), ("B".to_string(), 2, 2)]));
    fine.store_id = north.id.unwrap();
    fine.save(db).await.unwrap();
    assert_eq!(counters(db).await, [("A".to_string(), 2, 2), ("B".to_string(), 1, 1)]);
    fine.product_sku = None;
    fine.save(db).await.unwrap();
    assert_eq!(counters(db).await, [("A".to_string(), 1, 1), ("B".to_string(), 1, 1)]);
    assert!(fine.product(db).await.unwrap().is_none());
    tea.reviews().add(db, &mut fine).await.unwrap();
    assert_eq!((fine.product_sku.as_deref(), counters(db).await[0].2), (Some("TEA"), 2));

    // Through the reviews.
    assert_eq!(tea.authors().order("name").pluck::<String>(db, "name").await.unwrap(), ["Ada", "Bob"]);
    assert_eq!(titles(db, ada.products().order("title")).await, ["A", "B"]);
    assert_eq!(bodies(&store.reviews().order("id").all(db).await.unwrap()), ["Good", "Fine"]);

    // For many records at once.
    let all = "store, reviews.author, reviews.product.store, authors, detail, tags, notes";
    let products = Product::query().includes(all).order("title").all(db).await.unwrap();
    let loaded = |product: &Product| {
        let reviews = product.reviews.get().unwrap();
        let of = reviews.iter().map(|review| review.product.required().unwrap().store.required().unwrap().name.clone());
        let authors = product.authors.get().unwrap().iter().map(|author| author.name.clone());
        (product.store.required().unwrap().name.clone(), of.collect::<HashSet<_>>(), authors.collect::<HashSet<_>>())
    };
    let names = |all: &[&str]| all.iter().map(ToString::to_string).collect::<HashSet<_>>();
    assert_eq!(loaded(&products[0]), ("North".to_string(), names(&["North"]), names(&["Ada", "Bob"])));
    assert_eq!(loaded(&products[1]), ("South".to_string(), names(&["South"]), names(&["Ada"])));
    let authors = Author::query().includes("products").order("name").all(db).await.unwrap();
    assert_eq!(authors.iter().map(|author| author.products.get().unwrap().len()).collect::<Vec<_>>(), [2, 1]);

    // In queries.
    let unsold = Product::create(db, product(&south, "OLD", "C")).await.unwrap();
    assert_eq!(titles(db, Product::query().joins("reviews").filter("reviews.body = ?", ["Bad"])).await, ["B"]);
    assert_eq!(titles(db, Product::query().joins("reviews.author").filter("authors.name = ?", ["Bob"])).await, ["A"]);
    assert_eq!(titles(db, Product::query().joins("authors").filter("authors.name = ?", ["Ada"]).order("title")).await, ["A", "B"]);
    assert_eq!(Author::query().joins("products").filter("products.title = ?", ["A"]).count(db).await.unwrap(), 2);
    assert_eq!(Review::query().joins("product.store").filter("stores.name = ?", ["South"]).count(db).await.unwrap(), 1);
    assert_eq!(titles(db, Product::query().left_joins("reviews").filter("reviews.id IS NULL", ())).await, ["C"]);
    assert_eq!(titles(db, Product::query().where_missing("reviews")).await, ["C"]);
    assert_eq!(titles(db, Product::query().where_associated("reviews").order("title")).await, ["A", "B"]);
    assert_eq!(bodies(&Review::query().where_record("product", &tea).order("id").all(db).await.unwrap()), ["Good", "Fine"]);
    fine.update_column(db, "product_sku", None::<String>).await.unwrap();
    assert_eq!(bodies(&Review::query().where_missing("product").all(db).await.unwrap()), ["Fine"]);
    assert_eq!(Review::query().where_associated("product").count(db).await.unwrap(), 2);
    assert_eq!(Product::query().joins("reviews").count_by::<String>(db, "products.title").await.unwrap().len(), 2);
    Product::reset_counters(db, tea.id.required().unwrap(), &["reviews"]).await.unwrap();
    assert_eq!(counters(db).await[0], ("A".to_string(), 1, 1));

    // The parent notices.
    let long_ago = now() - 3.days();
    tea.reload(db).await.unwrap();
    tea.update_column(db, "updated_at", long_ago).await.unwrap();
    good.clone().update_attribute(db, "body", "Very good").await.unwrap();
    tea.reload(db).await.unwrap();
    assert!(now() - tea.updated_at < 1.minutes());
    bad.destroy(db).await.unwrap();
    assert_eq!(counters(db).await, [("A".to_string(), 1, 1), ("B".to_string(), 0, 0), ("C".to_string(), 0, 0)]);

    // Everything goes with the product, but nothing of the other one.
    other.reviews().create(db, review(&ada, "Again")).await.unwrap();
    tea.destroy(db).await.unwrap();
    assert_eq!(bodies(&Review::query().order("id").all(db).await.unwrap()), ["Fine", "Again"]);
    unsold.destroy(db).await.unwrap();
    south.destroy(db).await.unwrap();
    assert_eq!((Product::count(db).await.unwrap(), Review::count(db).await.unwrap()), (0, 1));
}

#[tokio::test]
async fn one_child_and_join_tables() {
    let (db, north, south) = stores("ck_tables").await;
    let db = &db;
    // All at once.
    let mut tea = product(&north, "TEA", "A");
    tea.detail = Detail { weight: 5, ..Default::default() }.into();
    tea.reviews.push(Review { body: "Good".into(), ..Default::default() });
    tea.save(db).await.unwrap();
    assert_eq!(tea.detail.required().unwrap().id, key(&north, "TEA"));
    assert_eq!((tea.reviews.get().unwrap()[0].product_sku.as_deref(), counters(db).await[0].2), (Some("TEA"), 1));
    let mut other = Product::create(db, product(&south, "TEA", "B")).await.unwrap();
    assert!(other.detail(db).await.unwrap().is_none());
    let detail = Product::find(db, key(&north, "TEA")).await.unwrap().detail(db).await.unwrap().unwrap();
    assert_eq!((detail.weight, detail.product(db).await.unwrap().title.as_str()), (5, "A"));
    assert_eq!(titles(db, Product::query().joins("detail").filter("details.weight > ?", [4])).await, ["A"]);
    assert_eq!(titles(db, Product::query().where_missing("detail")).await, ["B"]);
    let loaded = Product::query().includes("detail.product").order("title").all(db).await.unwrap();
    assert_eq!(loaded[0].detail.required().unwrap().product.required().unwrap().id, tea.id);
    assert!(loaded[1].detail.get().unwrap().is_none());

    // The other table has the whole key.
    let mut tags = Vec::new();
    for name in ["Green", "Hot", "New"] {
        tags.push(Tag::create(db, Tag { name: name.into(), ..Default::default() }).await.unwrap());
    }
    let names = async |tags: Query<Tag>| tags.order("name").pluck::<String>(db, "name").await.unwrap();
    tea.tags().add(db, &mut tags[0]).await.unwrap();
    tea.tags().add(db, &mut tags[1]).await.unwrap();
    other.tags.set_ids([tags[1].id.unwrap(), tags[2].id.unwrap()]);
    other.save(db).await.unwrap();
    assert_eq!(
        (names(tea.tags()).await, names(other.tags()).await),
        (vec!["Green".into(), "Hot".into()], vec!["Hot".into(), "New".into()])
    );
    assert_eq!(titles(db, tags[1].products().order("title")).await, ["A", "B"]);
    let loaded = Tag::query().includes("products.tags").order("name").all(db).await.unwrap();
    assert_eq!(loaded.iter().map(|tag| tag.products.get().unwrap().len()).collect::<Vec<_>>(), [1, 2, 1]);
    assert_eq!(loaded[0].products.get().unwrap()[0].tags.get().unwrap().len(), 2);
    assert_eq!(titles(db, Product::query().joins("tags").filter("tags.name = ?", ["New"])).await, ["B"]);
    assert_eq!(Tag::query().joins("products").filter("products.title = ?", ["A"]).count(db).await.unwrap(), 2);
    assert_eq!(Tag::query().where_missing("products").count(db).await.unwrap(), 0);

    tea.tags().remove(db, &mut tags[0]).await.unwrap();
    tags[2].products.set_ids([key(&north, "TEA")]);
    tags[2].save(db).await.unwrap();
    assert_eq!((names(tea.tags()).await, names(other.tags()).await), (vec!["Hot".into(), "New".into()], vec!["Hot".into()]));
    other.tags().clear(db).await.unwrap();
    assert_eq!((names(tea.tags()).await.len(), names(other.tags()).await.len()), (2, 0));
    tea.destroy(db).await.unwrap();
    assert_eq!((Detail::count(db).await.unwrap(), Tag::count(db).await.unwrap()), (0, 3));
    assert_eq!(Query::<Row>::table("products_tags").count(db).await.unwrap(), 0);
}

#[tokio::test]
async fn what_stays_without_its_owner() {
    let (db, north, _) = stores("ck_nullify").await;
    let db = &db;
    let store_id = north.id.unwrap();
    let mut order = Order::create(db, Order { store_id, total: 5, ..Default::default() }).await.unwrap();
    let mut lines = Vec::new();
    for quantity in 1..=4 {
        lines.push(order.lines().create(db, Line { quantity, ..Default::default() }).await.unwrap());
    }
    assert!(lines.iter().all(|line| line.store_id == store_id && line.order_id == order.number));
    let there = async || Line::query().order("quantity").pluck::<(i64, Option<i64>)>(db, "store_id, order_id").await.unwrap();
    let (with, without) = ((store_id, order.number), (store_id, None));

    order.lines().remove(db, &mut lines[0]).await.unwrap();
    assert_eq!((lines[0].store_id, lines[0].order_id), (store_id, None));
    assert_eq!(there().await, [without, with, with, with]);
    order.lines.set_ids([lines[0].id.unwrap(), lines[1].id.unwrap(), lines[2].id.unwrap()]);
    order.save(db).await.unwrap();
    assert_eq!(there().await, [with, with, with, without]);
    order.lines().where_eq("quantity", 2).clear(db).await.unwrap();
    assert_eq!(there().await, [with, without, with, without]);
    order.destroy(db).await.unwrap();
    assert_eq!(there().await, [without; 4]);
    assert_eq!(Line::query().where_missing("order").count(db).await.unwrap(), 4);

    // It can't be without its product, which is its key.
    let mut tea = Product::create(db, Product { detail: Detail::default().into(), ..product(&north, "TEA", "A") }).await.unwrap();
    tea.detail = HasOne::from(Detail { weight: 7, ..Default::default() });
    tea.save(db).await.unwrap();
    assert_eq!(Detail::query().pluck::<i64>(db, "weight").await.unwrap(), [7]);
}

#[tokio::test]
async fn parents_of_several_models() {
    let (db, north, south) = stores("ck_notes").await;
    let db = &db;
    let mut tea = Product::create(db, product(&north, "A_B~C", "A")).await.unwrap();
    let ada = Author::create(db, named("Ada")).await.unwrap();
    let note = |text: &str| Note { text: text.into(), ..Default::default() };
    let mine = tea.notes().create(db, note("Mine")).await.unwrap();
    assert_eq!((mine.notable_type.as_str(), mine.notable_id), ("Product", format!("{}_A~_B~~C", north.id)));
    Note::create(db, Note { notable: BelongsTo::of(tea.clone()), ..note("Too") }).await.unwrap();
    Note::create(db, Note { notable: BelongsTo::of(ada.clone()), ..note("Hers") }).await.unwrap();
    let other = Product::create(db, product(&south, "A_B~C", "B")).await.unwrap();
    assert_eq!((tea.notes().count(db).await.unwrap(), other.notes().count(db).await.unwrap()), (2, 0));

    let mut about = Vec::new();
    for note in Note::query().includes("notable").order("id").all(db).await.unwrap() {
        about.push(match note.notable.required().unwrap() {
            Notable::Product(product) => product.title.clone(),
            Notable::Author(author) => author.name.clone(),
        });
    }
    assert_eq!(about, ["A", "A", "Ada"]);
    assert_eq!(Note::query().where_record("notable", &tea).count(db).await.unwrap(), 2);
    let products = Product::query().includes("notes").order("title").all(db).await.unwrap();
    assert_eq!(products.iter().map(|product| product.notes.get().unwrap().len()).collect::<Vec<_>>(), [2, 0]);
    let error = Product::query().joins("notes").count(db).await.unwrap_err().to_string();
    assert_eq!(error, "a query can't compare `notable_id` with `store_id, sku`, because these aren't as many columns");

    let long_ago = now() - 3.days();
    tea.update_column(db, "updated_at", long_ago).await.unwrap();
    tea.notes().create(db, note("New")).await.unwrap();
    tea.reload(db).await.unwrap();
    assert!(now() - tea.updated_at < 1.minutes());
    tea.destroy(db).await.unwrap();
    assert_eq!(Note::query().pluck::<String>(db, "text").await.unwrap(), ["Hers"]);
}

/// A page of the site in one of its languages, with a picture and a text.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Page {
    #[model(primary_key = "locale, slug")]
    pub key: Id<(String, String)>,
    pub locale: String,
    pub slug: String,
    pub photo: HasOneAttached,
    pub body: HasRichText,
}
impl Model for Page {}

struct CreatePages;
impl Migration for CreatePages {
    fn version(&self) -> &'static str {
        "2"
    }
    fn name(&self) -> &'static str {
        "CreatePages"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("pages", |t| {
            t.primary_key_on(&["locale", "slug"]);
            t.string("locale").limit(5).not_null();
            t.string("slug").limit(50).not_null();
        });
    }
}

const VIEWS: [(&str, &str); 7] = [
    ("products/index.html", "{{ render(products) }}"),
    ("products/_product.html", "<li id=\"{{ dom_id(product) }}\">{{ link_to(product.title, product) }}</li>"),
    (
        "products/show.html",
        "{{ product.id }} {{ product.id[0] }} {{ product.id[1] }} {{ product.id | tojson }} {{ product_path(product.id) }} \
         {{ product.id == product.id }} {{ product.id == north.id }} {% call cache(product) %}cached{% endcall %} {{ edit_product_path(product) }}",
    ),
    (
        "products/edit.html",
        "{% call(f) form_with(model=product) %}{{ f.text_field('title') }}\
         {% for r in f.fields_for('reviews') %}{{ r.text_field('body') }}{{ r.hidden_id() }}{% endfor %}\
         {% call(d) f.fields_for('detail') %}{{ d.number_field('weight') }}{% endcall %}\
         {{ f.collection_check_boxes('tag_ids', tags, 'id', 'name') }}{% endcall %}",
    ),
    (
        "tags/edit.html",
        "{% call(f) form_with(model=tag) %}{{ f.collection_check_boxes('product_ids', products, 'id', 'title') }}{% endcall %}\
         {{ options_from_collection_for_select(products, 'id', 'title', products[0].id) }}",
    ),
    ("products/reviews.html", "{{ product.title }}: {{ product.reviews | map(attribute='body') | join(', ') }}"),
    ("pages/show.html", "{{ image_tag(page.photo) }}{{ page.body.html }}"),
];

type ProductKey = (i64, String);

fn routes(r: &mut Router) {
    r.get("/products", |c: Context| async move {
        let products = Product::query().order("title").all(c.db()?).await?;
        c.render("products/index", context! { products })
    });
    r.get("/products/:id", |c: Context| async move {
        let product = Product::find(c.db()?, c.id_as::<ProductKey>()?).await?;
        let north = Product::query().order("title").first_or_err(c.db()?).await?;
        if c.wants_json() { c.json(&product) } else { c.render("products/show", context! { product, north }) }
    })
    .name("product");
    r.get("/products/:id/edit", |c: Context| async move {
        let product = Product::query().includes("reviews, detail, tags").find(c.db()?, c.id_as::<ProductKey>()?).await?;
        c.render("products/edit", context! { product, tags => Tag::query().order("name").all(c.db()?).await? })
    })
    .name("edit_product");
    r.patch("/products/:id", |c: Context| async move {
        let mut product = Product::query().includes("reviews, detail, tags").find(c.db()?, c.id_as::<ProductKey>()?).await?;
        let detail = ["detail_attributes[id]", "detail_attributes[weight]"];
        let permitted = ["sku", "title", "reviews_attributes[][id]", "reviews_attributes[][body]", detail[0], detail[1], "tag_ids[]"];
        let params = c.params().expect("product", &permitted)?;
        product.update(c.db()?, &params).await?;
        Ok(c.redirect_to(c.path_to(&product)?))
    });
    r.get("/products/:product_id/reviews", |c: Context| async move {
        let product = Product::query().includes("reviews").find(c.db()?, c.id_of_as::<ProductKey>("product_id")?).await?;
        c.render("products/reviews", context! { product })
    });
    r.get("/tags/:id/edit", |c: Context| async move {
        let tag = Tag::query().includes("products").find(c.db()?, c.id()?).await?;
        c.render("tags/edit", context! { tag, products => Product::query().order("title").all(c.db()?).await? })
    });
    r.patch("/tags/:id", |c: Context| async move {
        let mut tag = Tag::query().includes("products").find(c.db()?, c.id()?).await?;
        tag.update(c.db()?, &c.params().expect("tag", &["product_ids[]"])?).await?;
        Ok(Response::text(tag.products().count(c.db()?).await?.to_string()))
    })
    .name("tag");
    r.get("/pages/:id", |c: Context| async move {
        let page = Page::query().includes("photo, body").find(c.db()?, c.id_as::<(String, String)>()?).await?;
        c.render("pages/show", context! { page })
    });
}

/// An app with the tables, and maybe with files.
async fn site(test: &str, files: &[(&str, &str)]) -> (TestClient, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let views = VIEWS.iter().map(|(name, content)| (format!("app/views/{name}"), *content));
    for (name, content) in files.iter().map(|(name, content)| (name.to_string(), *content)).chain(views) {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let db = support::database(test).await;
    let mut config = Config::defaults(Environment::Test);
    config.app_name = "shop".into();
    config.root = dir.path().to_path_buf();
    config.database.url = db.url().to_string();
    config.security.expose_detailed_errors = true;
    db.close().await;
    let app = Application::with_config(config).migrations(vec![Box::new(CreateStores), Box::new(CreatePages)]).routes(routes);
    (TestClient::build(app).await.unwrap(), dir)
}

#[tokio::test]
async fn pages_and_forms() {
    let (client, _dir) = site("ck_pages", &[]).await;
    let db = client.db();
    let north = Store::create(db, Store { name: "North".into(), ..Default::default() }).await.unwrap();
    let mut tags = Vec::new();
    for name in ["Hot", "New"] {
        tags.push(Tag::create(db, Tag { name: name.into(), ..Default::default() }).await.unwrap());
    }
    let mut tea = product(&north, "T-1", "A");
    tea.detail = Detail { weight: 5, ..Default::default() }.into();
    tea.reviews.push(Review { body: "Good".into(), ..Default::default() });
    tea.tags.set_ids([tags[0].id.unwrap()]);
    tea.save(db).await.unwrap();
    Product::create(db, product(&north, "A/B_~ <Ç", "B")).await.unwrap();
    let id = north.id.unwrap();

    let index = client.get("/products").await.assert_ok().body;
    let (tea_path, odd_path) = (format!("/products/{id}_T-1"), format!("/products/{id}_A%2FB~_~~%20%3C%C3%87"));
    assert!(index.contains(&format!("<li id=\"product_{id}_T-1\"><a href=\"{tea_path}\">A</a></li>")), "{index}");
    assert!(index.contains(&format!("<a href=\"{odd_path}\">B</a>")), "{index}");
    let show = client.get(&tea_path).await.assert_ok().body;
    assert_eq!(show, format!("{id}_T-1 {id} T-1 [{id},\"T-1\"] {tea_path} true true cached {tea_path}/edit"));
    let show = client.get(&odd_path).await.assert_ok().body;
    let parts = format!("{id}_A/B~_~~ &lt;Ç {id} A/B_~ &lt;Ç [{id},\"A/B_~ \\u003cÇ\"]");
    assert_eq!(show, format!("{parts} {odd_path} true false cached {odd_path}/edit"));
    let json: serde_json::Value = client.get_json(&odd_path).await.assert_ok().json();
    assert_eq!((&json["id"], &json["sku"], &json["store_id"]), (&json!([id, "A/B_~ <Ç"]), &json!("A/B_~ <Ç"), &json!(id)));
    let page = client.get(&format!("{tea_path}/reviews")).await.assert_ok().body;
    assert_eq!(page, "A: Good");
    for wrong in ["1", "x_T-1", "1_2_3", "_", "1_NONE"] {
        client.get(&format!("/products/{wrong}")).await.assert_status(404);
    }

    // The form knows the records by their keys.
    let edit = client.get(&format!("{tea_path}/edit")).await.assert_ok().body;
    assert!(edit.contains(&format!("action=\"{tea_path}\"")), "{edit}");
    assert!(
        edit.contains(&format!("name=\"product[detail_attributes][id]\" id=\"product_detail_attributes_id\" value=\"{id}_T-1\"")),
        "{edit}"
    );
    let review = tea.reviews.get().unwrap()[0].id.unwrap().to_string();
    let (detail, new) = (format!("{id}_T-1"), tags[1].id.unwrap().to_string());
    let fields = [
        ("product[reviews_attributes][0][id]", review.as_str()),
        ("product[reviews_attributes][0][body]", "Better"),
        ("product[reviews_attributes][1][body]", "Second"),
        ("product[detail_attributes][id]", detail.as_str()),
        ("product[detail_attributes][weight]", "8"),
        ("product[tag_ids][]", ""),
        ("product[tag_ids][]", new.as_str()),
    ];
    client.patch_form(&tea_path, &fields).await.assert_redirected_to(&tea_path);
    assert_eq!(bodies(&tea.reviews().order("id").all(db).await.unwrap()), ["Better", "Second"]);
    assert_eq!(Detail::query().pluck::<(String, i64)>(db, "sku, weight").await.unwrap(), [("T-1".to_string(), 8)]);
    assert_eq!(tea.tags().pluck::<String>(db, "name").await.unwrap(), ["New"]);
    let wrong = [("product[detail_attributes][id]", "7_T-1"), ("product[detail_attributes][weight]", "9")];
    client.patch_form(&tea_path, &wrong).await.assert_status(404);
    // With another key, it has another address.
    let moved = format!("/products/{id}_MOVED");
    client.patch_form(&odd_path, &[("product[sku]", "moved")]).await.assert_redirected_to(&moved);
    client.get(&odd_path).await.assert_status(404);
    client.get(&moved).await.assert_ok();

    // As one of several choices.
    let path = format!("/tags/{}", tags[1].id);
    let edit = client.get(&format!("{path}/edit")).await.assert_ok().body;
    let choice = |key: &str, more: &str| {
        format!("name=\"tag[product_ids][]\" id=\"tag_product_ids_{id}_{}\" value=\"{id}_{key}\"{more}>", key.to_lowercase())
    };
    assert!(edit.contains(&choice("T-1", " checked")) && edit.contains(&choice("MOVED", "")), "{edit}");
    let options = format!("<option value=\"{id}_T-1\" selected>A</option><option value=\"{id}_MOVED\">B</option>");
    assert!(edit.ends_with(&options), "{edit}");
    let ids = [format!("{id}_T-1"), format!("{id}_MOVED")];
    let fields = [("tag[product_ids][]", ""), ("tag[product_ids][]", &ids[0]), ("tag[product_ids][]", &ids[1])];
    assert_eq!(client.patch_form(&path, &fields).await.assert_ok().body, "2");
    assert_eq!(client.patch_form(&path, &fields[..1]).await.assert_ok().body, "0");
}

#[tokio::test]
async fn names_and_tokens() {
    let (client, _dir) = site("ck_tokens", &[]).await;
    let db = client.db();
    let north = Store::create(db, Store { name: "North".into(), ..Default::default() }).await.unwrap();
    let mut tea = Product::create(db, product(&north, "A/B_1", "Tea")).await.unwrap();
    client
        .app()
        .scope(async {
            let name = tea.to_global_id().unwrap();
            assert_eq!(name.to_string(), format!("gid://shop/Product/{}_A%2FB~_1", north.id));
            assert_eq!(name.to_string().parse::<GlobalId>().unwrap(), name);
            assert_eq!(name.find::<Product>(db).await.unwrap().unwrap().title, "Tea");
            let token = tea.signed_id("share", None).unwrap();
            assert_eq!(Product::find_signed(db, "share", &token).await.unwrap().unwrap().title, "Tea");
            assert!(Product::find_signed(db, "other", &token).await.unwrap().is_none());
            tea.update_attribute(db, "sku", "C").await.unwrap();
            assert!(name.find::<Product>(db).await.unwrap().is_none());
            assert!(Product::find_signed(db, "share", &token).await.unwrap().is_none());
        })
        .await;
    assert_eq!(
        (tea.dom_id(), tea.cache_key().starts_with(&format!("products/{}_C-", north.id))),
        (format!("product_{}_C", north.id), true)
    );
}

#[tokio::test]
async fn files_and_texts() {
    let (client, _dir) = site("ck_files", &[]).await;
    let db = client.db();
    let new = |locale: &str, slug: &str, text: &str| Page {
        locale: locale.into(),
        slug: slug.into(),
        photo: UploadedFile::new(format!("{locale}.png"), "image/png", b"x".to_vec()).into(),
        body: format!("<p>{text}</p>").into(),
        ..Default::default()
    };
    let mut start = Page::create(db, new("tr", "about_us", "Merhaba")).await.unwrap();
    Page::create(db, new("en", "about_us", "Hello")).await.unwrap();
    let all = Page::query().includes("photo, body").order("locale").all(db).await.unwrap();
    let shown = all.iter().map(|page| (page.photo.required().unwrap().filename.clone(), page.body.get().unwrap().to_plain_text()));
    assert_eq!(shown.collect::<Vec<_>>(), [("en.png".to_string(), "Hello".to_string()), ("tr.png".to_string(), "Merhaba".to_string())]);
    let page = client.get("/pages/tr_about~_us").await.assert_ok().body;
    assert!(page.contains("/tr.png\"") && page.contains("<p>Merhaba</p>"), "{page}");

    start.body.set("<p>Selam</p>");
    start.save(db).await.unwrap();
    let page = client.get("/pages/tr_about~_us").await.assert_ok().body;
    assert!(page.contains("<p>Selam</p>"), "{page}");
    start.destroy(db).await.unwrap();
    for table in ["active_storage_attachments", "action_text_rich_texts"] {
        assert_eq!(Query::<()>::table(table).pluck::<String>(db, "record_id").await.unwrap(), ["en_about~_us"], "{table}");
    }
}

#[tokio::test]
async fn fixtures_of_such_tables() {
    let files = [
        ("tests/fixtures/stores.yml", "north:\n  name: North\nsouth:\n  name: South\n"),
        (
            "tests/fixtures/products.yml",
            "tea:\n  store: north\n  sku: T-1\n  title: Tea\n  tags: hot, new\nCAKE:\n  store: south\n  title: Cake\n",
        ),
        ("tests/fixtures/details.yml", "one:\n  product: tea\n  weight: 5\n"),
        ("tests/fixtures/authors.yml", "ada:\n  name: Ada\n"),
        ("tests/fixtures/reviews.yml", "good:\n  product: tea\n  author: ada\n  body: Good\nlost:\n  store: south\n  body: Lost\n"),
        ("tests/fixtures/tags.yml", "hot:\n  name: Hot\nnew:\n  name: New\nold:\n  name: Old\n  products: CAKE\n"),
        ("tests/fixtures/notes.yml", "mine:\n  notable: tea (Product)\n  text: Mine\n"),
        ("tests/fixtures/orders.yml", "first:\n  store: north\n  total: 5\n"),
        ("tests/fixtures/lines.yml", "one:\n  order: first\n  quantity: 2\n"),
        ("tests/fixtures/readings.yml", "warm:\n  sensor: a\n  value: 20\n"),
    ];
    let (client, _dir) = site("ck_fixtures", &files).await;
    let db = client.db();
    let (north, tea, cake) =
        (client.fixture::<Store>("north").await, client.fixture::<Product>("tea").await, client.fixture::<Product>("CAKE").await);
    assert_eq!((tea.id.clone(), tea.title.as_str()), (key(&north, "T-1").into(), "Tea"));
    assert_eq!((cake.store_id, cake.sku.as_str()), (client.fixture::<Store>("south").await.id.unwrap(), "CAKE"));
    assert_eq!(tea.tags().order("name").pluck::<String>(db, "name").await.unwrap(), ["Hot", "New"]);
    assert_eq!(cake.tags().pluck::<String>(db, "name").await.unwrap(), ["Old"]);
    let detail: Detail = client.fixture("one").await;
    assert_eq!((detail.weight, detail.product(db).await.unwrap().title), (5, "Tea".to_string()));
    let (good, lost): (Review, Review) = (client.fixture("good").await, client.fixture("lost").await);
    assert_eq!((good.store_id, good.product_sku.as_deref()), (north.id.unwrap(), Some("T-1")));
    assert_eq!((lost.store_id, lost.product_sku.as_deref()), (cake.store_id, None));
    assert_eq!(bodies(&tea.reviews().all(db).await.unwrap()), ["Good"]);
    assert_eq!(tea.notes().pluck::<String>(db, "text").await.unwrap(), ["Mine"]);
    let order: Order = client.fixture("first").await;
    assert_eq!((order.store_id, order.lines().pluck::<i64>(db, "quantity").await.unwrap()), (north.id.unwrap(), vec![2]));
    let reading: Reading = client.fixture("warm").await;
    assert_eq!((reading.sensor.as_str(), reading.uuid.is_nil(), reading.value), ("a", false, Some(20)));
}
