//! Engines: parts of an application that come from other crates.

use noolara::app::Engine;
use noolara::prelude::*;
use noolara::record::Migration;
use noolara::testing::TestClient;
use tempfile::TempDir;

mod support;

/// What is in the crate of an engine.
mod shop {
    use noolara::app::{Engine, Files};
    use noolara::prelude::*;

    #[derive(Model, Debug, Clone, Default, Serialize)]
    #[model(namespace = "shop")]
    pub struct Product {
        pub id: Id,
        #[validates(presence)]
        pub name: String,
        #[has_many(dependent = "destroy")]
        pub reviews: HasMany<Review>,
        #[has_and_belongs_to_many]
        pub categories: HasMany<Category>,
        #[has_one_attached]
        pub photo: HasOneAttached,
        pub updated_at: Option<DateTime<Utc>>,
    }
    impl Model for Product {}

    #[derive(Model, Debug, Clone, Default, Serialize)]
    #[model(namespace = "shop")]
    pub struct Review {
        pub id: Id,
        pub product_id: i64,
        pub product: BelongsTo<Product>,
        pub body: String,
    }
    impl Model for Review {}

    #[derive(Model, Debug, Clone, Default, Serialize)]
    #[model(namespace = "shop")]
    pub struct Category {
        pub id: Id,
        pub name: String,
    }
    impl Model for Category {}

    pub struct ApplicationController;
    impl Controller for ApplicationController {}

    pub struct ProductsController;
    impl Controller for ProductsController {}
    impl Resource for ProductsController {
        async fn index(c: Context) -> Result<Response> {
            let products = Product::query().order("id").all(c.db()?).await?;
            c.render("index", context! { products })
        }

        async fn show(c: Context) -> Result<Response> {
            let product = Product::find(c.db()?, c.id()?).await?;
            c.render("show", context! { product })
        }

        async fn new(c: Context) -> Result<Response> {
            c.render("new", context! { product => Product::default() })
        }

        async fn create(c: Context) -> Result<Response> {
            let mut product = Product::new_from(&c.params().require("product")?.permit(&["name"]))?;
            match product.save(c.db()?).await {
                Ok(()) => Ok(c.redirect_to(c.path_to(&product)?).notice(c.t(".done"))),
                Err(Error::RecordInvalid(errors)) => c.render_status(422, "new", context! { product, errors }),
                Err(e) => Err(e),
            }
        }
    }

    pub mod migrate {
        pub mod m20260102000000_create_shop_products {
            use noolara::prelude::*;
            pub struct CreateShopProducts;
            impl Migration for CreateShopProducts {
                fn change(&self, s: &mut Schema) {
                    s.create_table("shop_products", |t| {
                        t.string("name").not_null();
                        t.datetime("updated_at");
                    });
                }
            }
        }
        pub mod m20260104000000_create_shop_reviews {
            use noolara::prelude::*;
            pub struct CreateShopReviews;
            impl Migration for CreateShopReviews {
                fn change(&self, s: &mut Schema) {
                    s.create_table("shop_reviews", |t| {
                        t.references("product").foreign_key("shop_products").not_null();
                        t.string("body").not_null();
                    });
                    s.create_table("shop_categories", |t| {
                        t.string("name").not_null();
                    });
                    s.create_table("shop_categories_shop_products", |t| {
                        t.without_id();
                        t.references("category").foreign_key("shop_categories").not_null();
                        t.references("product").foreign_key("shop_products").not_null();
                    });
                }
            }
        }

        pub fn all() -> Vec<Box<dyn noolara::record::Migration>> {
            vec![
                Box::new(m20260104000000_create_shop_reviews::CreateShopReviews),
                Box::new(m20260102000000_create_shop_products::CreateShopProducts),
            ]
        }
    }

    pub fn routes(r: &mut Router) {
        r.controller::<ApplicationController>(|r| {
            r.controller::<ProductsController>(|r| {
                r.root(ProductsController::index);
            });
            r.resources::<ProductsController>("products");
        });
    }

    pub const FILES: &[(&str, &[u8])] = &[
        ("app/assets/stylesheets/shop/application.css", b".product {}"),
        ("app/javascript/shop/application.js", b"import \"@hotwired/turbo-rails\""),
        (
            "app/views/shop/products/index.html",
            br#"<h1>{{ t(".title") }}</h1>{{ render(products) }}{{ link_to("New", new_product_path()) }}|{{ main_app.root_path() }}|{{ about_path() }}"#,
        ),
        (
            "app/views/shop/products/_product.html",
            br#"<p id="{{ dom_id(product) }}">{{ link_to(product.name, product) }}</p>"#,
        ),
        ("app/views/shop/products/show.html", br#"{{ render(product) }}{{ render("shared/hours") }}{{ render("back") }}"#),
        ("app/views/shop/products/new.html", br#"{% include "shared/title.html" %}{{ render("form") }}"#),
        (
            "app/views/shop/products/_form.html",
            br#"{% call(f) form_with(model=product) %}{{ f.error_messages() }}{{ f.label("name") }}{{ f.text_field("name") }}{{ f.submit() }}{% endcall %}"#,
        ),
        ("app/views/shop/application/_back.html", br#"{{ link_to("Back", products_path()) }}"#),
        ("app/views/shop/shared/_hours.html", b"<i>9-17</i>"),
        ("app/views/shop/shared/title.html", b"<h1>Shop</h1>"),
        (
            "config/locales/en.yml",
            b"en:\n  shop:\n    products:\n      index:\n        title: Our products\n      create:\n        done: Now it's in the shop.\n  activerecord:\n    models:\n      shop/product: Article\n    attributes:\n      product:\n        name: Label\n",
        ),
    ];

    pub fn engine() -> Engine {
        Engine::new("shop").files(Files::embedded(FILES)).routes(routes).migrations(migrate::all()).seeds(seed)
    }

    async fn seed(app: App) -> Result<()> {
        Product::create(app.db()?, Product { name: "Tea".into(), ..Default::default() }).await?;
        Ok(())
    }
}

/// An engine without pages.
mod notes {
    use noolara::app::Engine;

    pub mod m20240101000000_create_notes {
        use noolara::prelude::*;
        pub struct CreateNotes;
        impl Migration for CreateNotes {
            fn change(&self, s: &mut Schema) {
                s.create_table("notes_notes", |t| {
                    t.references("user").not_null();
                });
            }
        }
    }
    pub mod m20260102000000_add_title_to_notes {
        use noolara::prelude::*;
        pub struct AddTitleToNotes;
        impl Migration for AddTitleToNotes {
            fn change(&self, s: &mut Schema) {
                s.add_column("notes_notes", "title", ColumnType::Text);
            }
        }
    }

    pub fn engine() -> Engine {
        Engine::new("notes").migrations(vec![
            Box::new(m20240101000000_create_notes::CreateNotes),
            Box::new(m20260102000000_add_title_to_notes::AddTitleToNotes),
        ])
    }
}

/// The tables of the application.
mod db {
    use noolara::record::Migration;

    pub mod m20260101000000_create_users {
        use noolara::prelude::*;
        pub struct CreateUsers;
        impl Migration for CreateUsers {
            fn change(&self, s: &mut Schema) {
                s.create_table("users", |t| {
                    t.string("name").not_null();
                });
            }
        }
    }
    pub mod m20260103000000_create_wishes {
        use noolara::prelude::*;
        pub struct CreateWishes;
        impl Migration for CreateWishes {
            fn change(&self, s: &mut Schema) {
                s.create_table("wishes", |t| {
                    t.references("user").not_null();
                    t.references("product").foreign_key("shop_products").not_null();
                });
            }
        }
    }

    pub fn all() -> Vec<Box<dyn Migration>> {
        vec![Box::new(m20260101000000_create_users::CreateUsers), Box::new(m20260103000000_create_wishes::CreateWishes)]
    }
}

use shop::Product;

struct Site {
    client: TestClient,
    _dir: TempDir,
}

impl std::ops::Deref for Site {
    type Target = TestClient;
    fn deref(&self) -> &TestClient {
        &self.client
    }
}

const LAYOUT: (&str, &str) = ("app/views/layouts/application.html", "<nav>{{ root_path() }} {{ shop.root_path() }}</nav>{{ yield }}");

impl Site {
    /// An application with these files, on a new database.
    async fn new(test: &str, files: &[(&str, &str)], change: impl FnOnce(Application) -> Application) -> Site {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let app = change(application(&dir)).database(support::database(test).await).build().await.unwrap();
        app.migrator().unwrap().migrate().await.unwrap();
        Site { client: TestClient::new(app), _dir: dir }
    }

    async fn page(&self, path: &str) -> String {
        let response = self.get(path).await;
        assert_eq!(response.status, 200, "{path}: {}", noolara::support::strip_tags(&response.body));
        response.body
    }
}

fn application(dir: &TempDir) -> Application {
    let mut config = Config::defaults(Environment::Test);
    config.root = dir.path().to_path_buf();
    config.database.url = String::new();
    config.views.reload = false;
    config.security.expose_detailed_errors = true;
    Application::with_config(config)
}

fn routes(r: &mut Router) {
    r.root(home_page);
    r.get("/about", home_page);
    r.mount("/shop", shop::engine());
}

#[tokio::test]
async fn pages() {
    let home = r#"{{ shop.products_path() }} {{ shop.product_url(5, page=2) }} {{ url_for([shop, "products"]) }} {{ url_for(shop) }}"#;
    let site = Site::new("engine_pages", &[LAYOUT, ("app/views/home.html", home)], |app| app.routes(routes)).await;
    let nav = "<nav>/ /shop</nav>";
    assert_eq!(site.page("/").await, format!("{nav}/shop/products http://localhost/shop/products/5?page=2 /shop/products /shop"));

    // Its templates say `products_path()`, and mean their own. The layout is that of the application.
    let index = |products: &str| format!("{nav}<h1>Our products</h1>{products}<a href=\"/shop/products/new\">New</a>|/|/about");
    assert_eq!(site.page("/shop").await, index(""));
    let new = site.page("/shop/products/new").await;
    let form = "<h1>Shop</h1><form action=\"/shop/products\" accept-charset=\"UTF-8\" method=\"post\">";
    assert!(new.starts_with(&format!("{nav}{form}")), "{new}");
    let field = "<label for=\"product_name\">Label</label><input type=\"text\" name=\"product[name]\" id=\"product_name\" value=\"\">\
                 <input type=\"submit\" name=\"commit\" value=\"Create Article\"></form>";
    assert!(new.ends_with(field), "{new}");

    let refused = site.post_form("/shop/products", &[("product[name]", "")]).await;
    assert_eq!(refused.status, 422);
    assert!(refused.body.contains("<h2>1 error prohibited this article from being saved:</h2><ul><li>Label can&#39;t be blank</li></ul>"));
    site.post_form("/shop/products", &[("product[name]", "Tea")]).await.assert_redirected_to("/shop/products/1");
    let product = "<p id=\"product_1\"><a href=\"/shop/products/1\">Tea</a></p>";
    assert_eq!(site.page("/shop/products").await, index(product));
    assert_eq!(site.page("/shop/products/1").await, format!("{nav}{product}<i>9-17</i><a href=\"/shop/products\">Back</a>"));
}

#[tokio::test]
async fn the_application_has_the_last_word() {
    let files = [
        LAYOUT,
        ("app/views/layouts/shop/application.html", "{{ stylesheet_link_tag('application') }}<main>{{ yield }}</main>"),
        ("app/views/shop/products/show.html", "Mine: {{ render(product) }}{{ render('shared/hours') }}{{ products_path() }}"),
        ("app/views/shop/shared/_hours.html", "<i>always</i>"),
        ("app/views/shared/_hours.html", "<i>never</i>"),
        ("app/views/home.html", "{{ render('shared/hours') }}{{ render(product) }}{{ link_to('Buy', product) }}"),
        ("config/locales/en.yml", "en:\n  shop:\n    products:\n      index:\n        title: Products from here\n"),
    ];
    let site = Site::new("engine_overridden", &files, |app| {
        app.routes(|r| {
            r.root(|c: Context| async move {
                let product = Product::first(c.db()?).await?;
                c.render("home", context! { product })
            });
            r.get("/about", home_page);
            r.mount("/shop", shop::engine());
        })
    })
    .await;
    site.app().seed().await.unwrap();
    let product = "<p id=\"product_1\"><a href=\"/shop/products/1\">Tea</a></p>";
    let shown = site.page("/shop/products/1").await;
    assert_eq!(
        shown,
        format!("<link rel=\"stylesheet\" href=\"{}\"><main>Mine: {product}<i>always</i>/shop/products</main>", stylesheet(&shown))
    );
    assert!(stylesheet(&shown).starts_with("/assets/shop/application.css?v="), "{shown}");
    let style = site.get(stylesheet(&shown)).await;
    assert_eq!((style.status, style.body.as_str()), (200, ".product {}"));
    assert!(site.page("/shop").await.contains("<h1>Products from here</h1>"));
    // The records are at home in the engine wherever they are shown.
    let buy = "<a href=\"/shop/products/1\">Buy</a>";
    assert_eq!(site.page("/").await, format!("<nav>/ /shop</nav><i>never</i>{product}{buy}"));
}

/// Where an engine is doesn't matter to it, and it can be in several places.
#[tokio::test]
async fn mounted_twice() {
    struct MembersController;
    impl Controller for MembersController {
        async fn before_action(c: &mut Context) -> Result<()> {
            if c.param("tenant").as_deref() == Some("closed") { Err(Error::Forbidden) } else { Ok(()) }
        }

        fn layout() -> Layout {
            Layout::None
        }
    }
    let home = "{{ shop.products_path() }} {{ outlet.products_path('acme') }} {{ outlet.product_path('acme', 1) }}";
    let cached = "{% call cache('list') %}{{ products_path() }}{% endcall %} {{ shop.root_path() }}";
    let files = [("app/views/home.html", home), ("app/views/shop/products/show.html", cached)];
    let site = Site::new("engine_twice", &files, |app| {
        app.routes(|r| {
            r.root(home_page);
            r.get("/about", home_page);
            r.mount("/shop", shop::engine());
            r.controller::<MembersController>(|r| {
                r.mount("/:tenant/outlet", shop::engine()).name("outlet");
            });
        })
    })
    .await;
    assert_eq!(site.page("/").await, "/shop/products /acme/outlet/products /acme/outlet/products/1");
    // Links stay where the visitor is, and in the same scope.
    let index = |new: &str| format!("<h1>Our products</h1><a href=\"{new}\">New</a>|/|/about");
    assert_eq!(site.page("/shop").await, index("/shop/products/new"));
    assert_eq!(site.page("/acme/outlet").await, index("/acme/outlet/products/new"));
    assert_eq!(site.get("/closed/outlet").await.status, 403);
    let created = site.post_form("/acme/outlet/products", &[("product[name]", "Tea")]).await;
    created.assert_redirected_to("/acme/outlet/products/1");
    // So do those that are kept in the cache.
    for _ in 0..2 {
        assert_eq!(site.page("/shop/products/1").await, "/shop/products /shop");
        assert_eq!(site.page("/acme/outlet/products/1").await, "/acme/outlet/products /shop");
    }
    // Its tables are there once.
    assert_eq!(site.app().migrator().unwrap().applied_versions().await.unwrap().iter().filter(|v| v.starts_with("shop.")).count(), 2);
}

/// The names of migrations without those of the framework.
fn own(done: Vec<String>) -> Vec<String> {
    let is_own = |name: &String| !name.starts_with("0000") && !name.starts_with("reverted 0000");
    done.into_iter().filter(is_own).collect()
}

const PRODUCTS: &str = "shop.20260102000000 CreateShopProducts";
const REVIEWS: &str = "shop.20260104000000 CreateShopReviews";
const USERS: &str = "20260101000000 CreateUsers";
const WISHES: &str = "20260103000000 CreateWishes";

#[tokio::test]
async fn migrations() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = application(&dir).migrations(db::all()).routes(routes).database(support::database("engine_migrations").await).build().await?;
    let migrator = app.migrator()?;
    // Everything runs in the order in which it was written.
    assert_eq!(own(migrator.migrate().await?), [USERS, PRODUCTS, WISHES, REVIEWS]);
    assert_eq!(migrator.current_version().await?.as_deref(), Some("20260103000000"));
    let reverted = |names: &[&str]| names.iter().map(|name| format!("reverted {name}")).collect::<Vec<_>>();
    assert_eq!(migrator.rollback(2).await?, [REVIEWS, WISHES]);
    assert_eq!(migrator.migrate().await?, [WISHES, REVIEWS]);
    assert_eq!(
        migrator.migrate_to("20260102000000").await.unwrap_err().to_string(),
        "Migration error: there is no migration with version 20260102000000"
    );
    assert_eq!(migrator.migrate_to("shop.20260102000000").await?, reverted(&[REVIEWS]));
    assert_eq!(migrator.migrate_to("20260101000000").await?, reverted(&[WISHES, PRODUCTS]));
    assert_eq!(migrator.migrate_to("shop.20260104000000").await?, [PRODUCTS, REVIEWS]);
    // Without the engine.
    assert_eq!(migrator.migrate_to("shop.0").await?, reverted(&[REVIEWS, PRODUCTS]));
    assert_eq!(migrator.current_version().await?.as_deref(), Some("20260101000000"));
    let error = migrator.migrate_to("shoe.0").await.unwrap_err().to_string();
    assert!(error.contains("there are no migrations of an engine shoe"), "{error}");
    let status = migrator.status().await?.into_iter().filter(|migration| !migration.version.starts_with("0000"));
    let status: Vec<_> = status.map(|migration| (migration.version, migration.applied)).collect();
    let expected = [("20260101000000", true), ("shop.20260102000000", false), ("20260103000000", false), ("shop.20260104000000", false)];
    assert_eq!(status, expected.map(|(version, applied)| (version.to_string(), applied)));
    Ok(())
}

/// The schema has the tables of engines too, and says how far they are.
#[tokio::test]
async fn schema() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let application = || application(&dir).migrations(db::all()).routes(routes);
    let app = application().database(support::database("engine_schema").await).build().await?;
    let migrator = app.migrator()?;
    migrator.migrate().await?;
    let whole = migrator.dump_schema().await?;
    let dialect = app.db()?.dialect();
    let versions = format!("    s.version(\"20260103000000\", Dialect::{dialect:?});\n    s.engine(\"shop\", \"20260104000000\");\n\n");
    assert!(whole.contains(&versions), "{whole}");
    for table in ["shop_categories", "shop_categories_shop_products", "shop_products", "shop_reviews", "users", "wishes"] {
        assert!(whole.contains(&format!("s.create_table(\"{table}\"")), "{table}: {whole}");
    }
    // One that ran later than others of the same engine is missing.
    migrator.down("shop.20260104000000").await?;
    assert!(migrator.dump_schema().await?.contains("s.engine(\"shop\", \"20260102000000\");"));
    migrator.up("shop.20260104000000").await?;
    app.db()?.execute("DELETE FROM schema_migrations WHERE version = 'shop.20260102000000'", &[]).await?;
    let error = migrator.dump_schema().await.unwrap_err().to_string();
    assert!(error.contains("migration shop.20260102000000 CreateShopProducts hasn't run, but later ones have"), "{error}");

    // New databases are made from it. What has come to the engine since then runs afterwards.
    let define = |s: &mut Schema| {
        s.version("20260103000000", dialect);
        s.engine("shop", "20260102000000");
        // This one isn't here any more.
        s.engine("gone", "20250101000000");
        shop::migrate::m20260102000000_create_shop_products::CreateShopProducts.up(s);
        db::all().iter().for_each(|migration| migration.up(s));
    };
    let app = application().schema(define).database(support::database("engine_from_schema").await).build().await?;
    let migrator = app.migrator()?;
    assert_eq!(own(migrator.migrate().await?), ["20260103000000 schema", REVIEWS]);
    assert!(migrator.pending().await?.is_empty());
    assert_eq!(migrator.migrate().await?, [""; 0]);
    let own_versions: Vec<_> = migrator.applied_versions().await?.into_iter().filter(|version| !version.starts_with("0000")).collect();
    let expected =
        ["20260101000000", "20260103000000", "gone.20250101000000", "shop.20260102000000", "shop.20260104000000"].map(String::from);
    assert_eq!(own_versions, expected);
    let again = migrator.dump_schema().await?;
    assert_eq!(again.replace("    s.engine(\"gone\", \"20250101000000\");\n", ""), whole);
    Ok(())
}

/// An application without tables of its own.
#[tokio::test]
async fn schema_of_engines_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = application(&dir).routes(routes).database(support::database("engine_schema_alone").await).build().await?;
    app.migrator()?.migrate().await?;
    let whole = app.migrator()?.dump_schema().await?;
    let dialect = app.db()?.dialect();
    let versions = format!("    s.version(\"0\", Dialect::{dialect:?});\n    s.engine(\"shop\", \"20260104000000\");\n\n");
    assert!(whole.contains(&versions), "{whole}");
    let define = |s: &mut Schema| {
        s.version("0", dialect);
        s.engine("shop", "20260104000000");
        shop::migrate::all().iter().rev().for_each(|migration| migration.up(s));
    };
    let app = application(&dir).routes(routes).schema(define).database(support::database("engine_from_alone").await).build().await?;
    assert_eq!(own(app.migrator()?.migrate().await?), ["shop.20260104000000 schema"]);
    assert_eq!(app.migrator()?.dump_schema().await?, whole);
    // A database that has seen other migrations gets those that it lacks.
    let db = support::database("engine_added").await;
    let users: Vec<Box<dyn Migration>> = vec![Box::new(db::m20260101000000_create_users::CreateUsers)];
    application(&dir).migrations(users).database(db.clone()).build().await?.migrator()?.migrate().await?;
    let app = application(&dir).migrations(db::all()).routes(routes).schema(define).database(db).build().await?;
    assert_eq!(app.migrator()?.migrate().await?, [PRODUCTS, WISHES, REVIEWS]);
    Ok(())
}

/// An engine can be older than the application, and still need its tables.
#[tokio::test]
async fn migrations_after_those_of_the_application() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let order = async |notes: Engine| {
        let app = application(&dir).migrations(db::all()).engine(notes).routes(routes);
        let app = app.database(support::database("engine_after").await).build().await?;
        app.migrator()?.migrate().await.map(own)
    };
    const NOTES: &str = "notes.20240101000000 CreateNotes";
    const TITLES: &str = "notes.20260102000000 AddTitleToNotes";
    match order(notes::engine()).await {
        Ok(done) => assert_eq!(done, [NOTES, USERS, TITLES, PRODUCTS, WISHES, REVIEWS]),
        // Only SQLite takes a foreign key to a table that isn't there.
        Err(e) => assert!(support::is_server() && e.to_string().contains(NOTES), "{e}"),
    }
    let after = |version: &str| notes::engine().migrate_after(version);
    assert_eq!(order(after("20260101000000")).await?, [USERS, NOTES, TITLES, PRODUCTS, WISHES, REVIEWS]);
    assert_eq!(order(after("20260103000000")).await?, [USERS, PRODUCTS, WISHES, NOTES, TITLES, REVIEWS]);
    Ok(())
}

async fn home_page(c: Context) -> Result<Response> {
    c.render("home", context! {})
}

#[tokio::test]
async fn names_of_routes() {
    #[derive(Model, Debug, Clone, Default, Serialize)]
    struct User {
        id: Id,
        name: String,
    }
    impl Model for User {}

    /// `/names?of=shop.products` in the application, and `/en/shop/names?...` in the engine.
    async fn names(c: Context) -> Result<Response> {
        let (name, id) = (c.param("of").unwrap_or_default(), c.param("id"));
        let args: Vec<&dyn std::fmt::Display> = id.iter().map(|id| id as _).collect();
        Ok(Response::text(c.path_for(&name, &args).unwrap_or_else(|e| e.to_string())))
    }
    async fn records(c: Context) -> Result<Response> {
        let (product, user) = (Product::first(c.db()?).await?, User::first(c.db()?).await?);
        let (product, user) = (product.unwrap(), user.unwrap());
        let paths = [c.path_to(&product)?, c.path_to(&user)?];
        c.render("records", context! { product, user, paths })
    }
    let template = "{{ paths | join(' ') }} {{ url_for(product) }} {{ url_for(user) }} {{ url_for([shop, product]) }} \
                    {{ url_for([main_app, user]) }} {{ url_for(main_app) }} {{ url_for([shop, 'new', 'product']) }}";
    let files = [("app/views/records.html", template), ("app/views/shop/records.html", template), ("app/views/home.html", "")];
    let site = Site::new("engine_names", &files, |app| {
        app.migrations(db::all()).routes(|r| {
            r.root(home_page);
            r.get("/names", names);
            r.get("/records", records);
            r.get("/users/:id", home_page).name("user");
            r.scope("(/:locale)", |r| {
                let engine = shop::engine().routes(|r| {
                    r.get("/names", names);
                    r.get("/records", records);
                });
                r.mount("/shop", engine);
            });
        })
    })
    .await;
    let user = User { name: "Ada".into(), ..Default::default() };
    User::create(site.db(), user).await.unwrap();
    Product::create(site.db(), Product { name: "Tea".into(), ..Default::default() }).await.unwrap();

    for (path, expected) in [
        ("/names?of=root", "/"),
        ("/names?of=main_app.root", "/"),
        ("/names?of=shop.root", "/shop"),
        ("/names?of=shop.product&id=3", "/shop/products/3"),
        ("/names?of=product&id=3", "undefined route helper `product_path`; that of the engine is `shop.product_path`"),
        ("/names?of=shop.goods", "undefined route helper `shop.goods_path`"),
        ("/shop/names?of=root", "/shop"),
        ("/shop/names?of=main_app.root", "/"),
        ("/shop/names?of=product&id=3", "/shop/products/3"),
        ("/shop/names?of=shop.product&id=3", "/shop/products/3"),
        // Those of the application are found too, as long as there is no other one.
        ("/shop/names?of=user&id=3", "/users/3"),
        ("/shop/names?of=main_app.product&id=3", "undefined route helper `product_path`; that of the engine is `shop.product_path`"),
        // Nobody gets out of their language.
        ("/tr/shop/names?of=product&id=3", "/tr/shop/products/3"),
        ("/tr/shop/names?of=main_app.root", "/"),
    ] {
        assert_eq!(site.page(path).await, expected, "{path}");
    }
    let expected = |start: &str| {
        let product = format!("{start}/shop/products/1");
        format!("{product} /users/1 {product} /users/1 {product} /users/1 / {start}/shop/products/new")
    };
    assert_eq!(site.page("/records").await, expected(""));
    assert_eq!(site.page("/shop/records").await, expected(""));
    assert_eq!(site.page("/tr/shop/records").await, expected("/tr"));
}

/// What the crate of an engine can add, all at once.
mod club {
    use noolara::app::{Engine, Files};
    use noolara::cable::Broadcastable;
    use noolara::prelude::*;

    #[derive(Model, Debug, Clone, Default, Serialize)]
    #[model(namespace = "club")]
    pub struct Member {
        pub id: Id,
        pub name: String,
    }
    impl Model for Member {
        async fn after_create_commit(&self, _db: &Db) -> Result<()> {
            self.broadcast_to("members").append().await
        }
    }

    pub mod m20260105000000_create_club_members {
        use noolara::prelude::*;
        pub struct CreateClubMembers;
        impl Migration for CreateClubMembers {
            fn change(&self, s: &mut Schema) {
                s.create_table("club_members", |t| {
                    t.string("name").not_null();
                });
            }
        }
    }

    pub struct MemberMailer;
    impl MemberMailer {
        pub fn welcome(member: &Member) -> Result<Mail> {
            Ok(Mail::render("club/member_mailer/welcome", context! { member })?.to("ada@example.com"))
        }
    }

    #[derive(Serialize, Deserialize)]
    pub struct WelcomeJob {
        pub member: i64,
    }
    impl Job for WelcomeJob {
        async fn perform(self, app: App) -> Result<()> {
            let member = Member::find(app.db()?, self.member).await?;
            MemberMailer::welcome(&member)?.deliver_now().await
        }
    }

    /// Something that the application can replace.
    #[derive(Clone, Copy)]
    pub struct Rules(pub &'static str);

    pub struct MembersController;
    impl Controller for MembersController {}
    impl MembersController {
        pub async fn index(c: Context) -> Result<Response> {
            let rules = c.app().state::<Rules>().map(|rules| rules.0);
            c.render("index", context! { rules, members => Member::all(c.db()?).await? })
        }

        pub async fn create(c: Context) -> Result<Response> {
            let member = Member::create(c.db()?, Member { name: "Ada".into(), ..Default::default() }).await?;
            WelcomeJob { member: member.id.unwrap() }.perform_later().await?;
            Ok(c.redirect_to(c.path_for("members", &[])?))
        }
    }

    const FILES: &[(&str, &[u8])] = &[
        ("app/javascript/club/application.js", b"import \"@hotwired/turbo-rails\"; import \"club/clock\""),
        ("app/javascript/club/clock.js", b"export default 1"),
        ("app/views/layouts/club/application.html", br#"{{ javascript_importmap_tags() }}<main>{{ yield }}</main>"#),
        ("app/views/layouts/club/mailer.html", b"<body>{{ yield }}</body>"),
        (
            "app/views/club/members/index.html",
            br#"{{ rules }} {{ motto() }} {{ greeting() }} {{ t("club.name") }} {{ t("club.place") }}{{ render(members) }}"#,
        ),
        ("app/views/club/members/_member.html", br#"<a id="{{ dom_id(member) }}" href="{{ members_path() }}">{{ member.name }}</a>"#),
        ("app/views/club/member_mailer/welcome.html", br#"{{ member.name }}: {{ members_url() }}"#),
        (
            "config/locales/en.yml",
            b"en:\n  club:\n    name: Club\n    member_mailer:\n      welcome:\n        subject: Welcome to the club\n",
        ),
    ];

    pub fn engine() -> Engine {
        Engine::new("club")
            .files(Files::embedded(FILES))
            .routes(|r| {
                r.controller::<MembersController>(|r| {
                    r.get("/members", MembersController::index).name("members");
                    r.post("/members", MembersController::create);
                });
            })
            .migrations(vec![Box::new(m20260105000000_create_club_members::CreateClubMembers)])
            .seeds(
                |app| async move { Member::create(app.db()?, Member { name: "Founder".into(), ..Default::default() }).await.map(|_| ()) },
            )
            .include(|app| {
                app.job::<WelcomeJob>()
                    .manage(Rules("Be nice."))
                    .helpers(|env| {
                        env.add_function("motto", || "Together");
                        env.add_function("greeting", || "Hello");
                    })
                    .i18n(|i18n| i18n.add_translations("en", json!({ "club": { "place": "Everywhere" } })))
                    // It can need another one.
                    .engine(house::engine())
            })
    }

    mod house {
        use super::*;

        pub fn engine() -> Engine {
            Engine::new("house")
                .seeds(
                    |app| async move { Member::create(app.db()?, Member { name: "House".into(), ..Default::default() }).await.map(|_| ()) },
                )
                .include(|app| {
                    app.manage(Rules("No rules.")).helpers(|env| {
                        env.add_function("motto", || "Alone");
                        env.add_function("greeting", || "Hi");
                    })
                })
        }
    }
}

#[tokio::test]
async fn everything_else() {
    let files = [("app/javascript/application.js", ""), ("app/views/home.html", "{{ motto() }} {{ greeting() }}")];
    let routes = |r: &mut Router| {
        r.root(home_page);
        r.mount("/club", club::engine());
    };
    let site = Site::new("engine_parts", &files, |app| app.routes(routes)).await;
    let page = site.page("/club/members").await;
    // Its pages have a layout and scripts of their own.
    assert!(page.contains("\"club/clock\":\"/assets/club/clock.js?v="), "{page}");
    assert!(page.contains("<script type=\"module\">import \"club/application\"</script><main>"), "{page}");
    for early in ["turbo.js", "club/application.js", "club/clock.js"] {
        assert!(page.contains(&format!("<link rel=\"modulepreload\" href=\"/assets/{early}?v=")), "{early}: {page}");
    }
    assert!(!page.contains("href=\"/assets/application.js"), "{page}");
    assert!(page.ends_with("<main>Be nice. Together Hello Club Everywhere</main>"), "{page}");

    // Records, jobs and mails say where they are at home too.
    site.post_form("/club/members", &[]).await.assert_redirected_to("/club/members");
    while site.app().jobs().perform_enqueued().await.unwrap() > 0 {}
    let [mail] = &site.app().mailer().deliveries()[..] else { panic!("there should be one mail") };
    assert_eq!(mail.subject, "Welcome to the club");
    assert_eq!(mail.html_body.as_deref(), Some("<body>Ada: http://localhost:3000/club/members</body>"));
    let member = "<a id=\"member_1\" href=\"/club/members\">Ada</a>";
    let appended = format!("<turbo-stream action=\"append\" target=\"members\"><template>{member}</template></turbo-stream>");
    assert_eq!(site.app().cable().broadcasts("members"), [json!(appended)]);

    // Those that it needs come first.
    site.app().seed().await.unwrap();
    let names: Vec<String> = club::Member::query().order("id").pluck(site.db(), "name").await.unwrap();
    assert_eq!(names, ["Ada", "House", "Founder"]);
}

/// Whatever an engine adds, the application can say something else.
#[tokio::test]
async fn the_application_replaces_parts() {
    let motto = |app: Application| app.helpers(|env| env.add_function("motto", || "Mine"));
    let routes = |app: Application| {
        app.routes(|r| {
            r.mount("/club", club::engine());
        })
    };
    let rules = |app: Application| {
        let place = json!({ "club": { "place": "Here" } });
        app.manage(club::Rules("Mine too.")).i18n(move |i18n| i18n.add_translations("en", place.clone()))
    };
    // Before or after the engine makes no difference.
    let site = Site::new("engine_replaced", &[], |app| rules(routes(motto(app)))).await;
    let page = site.page("/club/members").await;
    assert!(page.ends_with("<main>Mine too. Mine Hello Club Here</main>"), "{page}");
    let site = Site::new("engine_replaced", &[], |app| motto(routes(rules(app)))).await;
    assert_eq!(site.page("/club/members").await, page);
}

#[tokio::test]
async fn mistakes() {
    let build = |change: fn(Application) -> Application| async move {
        let dir = tempfile::tempdir().unwrap();
        change(application(&dir)).build().await.map(|_| ()).unwrap_err().to_string()
    };
    let error = build(|app| app.engine(shop::engine())).await;
    assert!(error.contains("the engine shop has routes: say where they begin with r.mount(\"/shop\", shop::engine())"), "{error}");
    let error = build(|app| {
        app.routes(|r| {
            r.mount("/a", shop::engine());
            r.mount("/b", shop::engine());
        })
    })
    .await;
    assert!(
        error.contains("two engines are mounted as `shop`; give one of them another name: r.mount(\"/...\", ...).name(\"other_shop\")"),
        "{error}"
    );
    let error = build(|app| app.routes(|r| r.mount("/shop", shop::engine()).name("My Shop"))).await;
    assert!(error.contains("the engine shop can't be mounted as `My Shop`: its name has to be like `help_desk`"), "{error}");
    let error = build(|app| app.routes(|r| r.mount("/shop", shop::engine()).name("params"))).await;
    let hint = "give it another name: r.mount(\"/...\", shop::engine()).name(\"...\")";
    assert!(error.contains(&format!("templates know `params` as something else than the engine shop; {hint}")), "{error}");
    // That's one of the application.
    let error = build(|app| app.routes(routes).helpers(|env| env.add_function("shop", || ""))).await;
    assert!(error.contains("templates know `shop` as something else than the engine shop"), "{error}");
    for name in ["Shop", "help-desk", "main_app", "layouts", "application", "", "1st"] {
        let dir = tempfile::tempdir().unwrap();
        let error = application(&dir).engine(Engine::new(name)).build().await.map(|_| ()).unwrap_err().to_string();
        assert!(error.contains(&format!("an engine can't be called `{name}`: its name has to be like `help_desk`")), "{error}");
    }
    let error = build(|app| {
        app.engine(Engine::new("shop")).routes(|r| {
            r.mount("/shop", shop::engine());
        })
    })
    .await;
    assert!(error.contains("there are two engines with the name shop: from tests/engines.rs:"), "{error}");
}

/// The controller around an engine tells it what it can't know.
#[tokio::test]
async fn who_is_signed_in() {
    #[derive(Debug, Clone)]
    struct Customer(String);

    struct SignedInController;
    impl Controller for SignedInController {
        async fn before_action(c: &mut Context) -> Result<()> {
            if let Some(name) = c.param("user") {
                c.set_local(Customer(name));
            }
            Ok(())
        }
    }

    async fn cart(c: Context) -> Result<Response> {
        let Customer(name) = c.local().ok_or(Error::Unauthorized)?;
        Ok(Response::text(format!("the cart of {name}")))
    }

    let site = Site::new("engine_visitor", &[], |app| {
        app.routes(|r| {
            r.controller::<SignedInController>(|r| {
                r.mount(
                    "/shop",
                    Engine::new("shop").routes(|r| {
                        r.get("/cart", cart);
                    }),
                );
            });
        })
    })
    .await;
    assert_eq!(site.page("/shop/cart?user=Ada").await, "the cart of Ada");
    site.get("/shop/cart").await.assert_status(401);
}

/// Files with fixtures can be in a directory with the name of the engine, or have it in their own.
#[tokio::test]
async fn fixtures() {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in [
        ("shop/products.yml", "tea:\n  name: Tea\n  categories: drinks, gifts\n"),
        ("shop_categories.yml", "drinks:\n  name: Drinks\ngifts:\n  name: Gifts\n"),
        ("shop/reviews.yml", "good:\n  product: tea\n  body: Good\n"),
    ] {
        let path = dir.path().join("tests/fixtures").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let app = application(&dir).routes(routes).database(support::database("engine_fixtures").await);
    let client = TestClient::build(app).await.unwrap();
    let tea: Product = client.fixture("tea").await;
    let names: Vec<String> = tea.categories().order("name").pluck(client.db(), "name").await.unwrap();
    assert_eq!(names, ["Drinks", "Gifts"]);
    assert_eq!(tea.reviews().count(client.db()).await.unwrap(), 1);
}

fn stylesheet(page: &str) -> &str {
    page.split("href=\"").nth(1).unwrap().split('"').next().unwrap()
}
