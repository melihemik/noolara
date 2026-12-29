//! What generators write, for all of them together.

use super::*;

/// A new application, or an engine, in a directory of its own.
struct App {
    dir: tempfile::TempDir,
    name: &'static str,
}

impl App {
    fn new(options: &str) -> App {
        App::called("blog", &format!("--skip-ci --skip-docker {options}"))
    }

    fn engine(options: &str) -> App {
        App::called("shop", &format!("--engine --skip-ci {options}"))
    }

    fn called(name: &'static str, options: &str) -> App {
        let app = App { dir: tempfile::tempdir().unwrap(), name };
        let args = format!("{name} --skip-git {options}");
        new_app(app.dir.path(), &args.split_whitespace().map(String::from).collect::<Vec<_>>()).unwrap();
        app
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join(self.name)
    }

    fn generate(&self, args: &str) {
        self.try_generate(args).unwrap_or_else(|e| panic!("generate {args}: {e}"));
    }

    fn try_generate(&self, args: &str) -> Result<()> {
        generate(&self.root(), &args.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    fn destroy(&self, args: &str) {
        let args: Vec<String> = args.split_whitespace().map(String::from).collect();
        destroy(&self.root(), &args).unwrap_or_else(|e| panic!("destroy {args:?}: {e}"));
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn contains(&self, path: &str, parts: &[&str]) {
        let text = self.read(path);
        for part in parts {
            assert!(text.contains(part), "{part:?} is missing in {path}:\n{text}");
        }
    }

    /// All files with what is in them.
    fn files(&self) -> BTreeMap<String, String> {
        fn add(files: &mut BTreeMap<String, String>, root: &Path, dir: &Path) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                match entry.path() {
                    path if path.is_dir() => add(files, root, &path),
                    path => {
                        let name = path.strip_prefix(root).unwrap().display().to_string();
                        files.insert(name, std::fs::read_to_string(&path).unwrap());
                    }
                }
            }
        }
        let mut files = BTreeMap::new();
        add(&mut files, &self.root(), &self.root());
        files
    }

    /// Every one of these commands does something, and `destroy` takes all of it back.
    fn takes_back(&self, commands: &[&str]) {
        let before = self.files();
        for args in commands {
            self.generate(args);
            assert_ne!(self.files(), before, "generate {args} does nothing");
            let args = args.trim_end_matches(" --queue=low").trim_end_matches(" --system-test");
            self.destroy(args);
            let after = self.files();
            let different: Vec<_> = after.iter().filter(|(path, text)| before.get(*path) != Some(text)).collect();
            assert!(different.is_empty(), "destroy {args} leaves {different:#?}");
            assert_eq!(after.len(), before.len(), "destroy {args} removes too much");
        }
    }

    /// The migration whose name ends like this.
    fn migration(&self, name: &str) -> String {
        let files = self.files();
        let found = files.iter().find(|(path, _)| path.starts_with("src/db/migrate/") && path.ends_with(&format!("_{name}.rs")));
        found.unwrap_or_else(|| panic!("there is no migration {name} in {:?}", files.keys())).1.clone()
    }
}

#[test]
fn everything_can_be_taken_back() {
    App::new("").takes_back(&[
        "scaffold Post title:string! body:text user:references cover:attachment --no-migration",
        "scaffold admin/product name:string! price:decimal{10,2} --system-test",
        "resource Category name:string!:uniq",
        "model Tag name:string",
        "scaffold Dog name:string! --database=animals",
        "migration AddViewsToPosts views:integer",
        "controller Pages about contact",
        "controller admin/dashboard index",
        "authentication",
        "rich_text",
        "mailer User welcome receipt",
        "mailbox Replies",
        "job WeeklyReport --queue=low",
        "job SendInvoice order:references copies:integer note:text at:datetime",
        "channel Chat speak",
        "stimulus clipboard",
        "task reports send clean",
        "integration_test checkout",
        "system_test checkout",
    ]);
    App::engine("").takes_back(&[
        "scaffold Product title:string! maker:references photo:attachment --system-test",
        "scaffold admin/product name:string! price:decimal{10,2}",
        "resource Category name:string!:uniq",
        "model Comment body:text subject:references{product,maker}",
        "migration CreateProduct name:string",
        "migration AddPriceToProducts price:decimal",
        "migration CreateJoinTableProductsTags products tags",
        "controller Pages about contact",
        "controller admin/dashboard index",
        "rich_text",
        "mailer User welcome receipt",
        "mailbox Replies",
        "job Cleanup --queue=low",
        "channel Chat speak",
        "stimulus clipboard",
        "task reports send clean",
        "integration_test checkout",
        "system_test checkout",
    ]);
}

#[test]
fn system_tests() {
    let app = App::called("blog", "");
    let before = app.files();
    app.generate("system_test checkout");
    app.generate("scaffold Post title:string! published:boolean user:references --system-test");
    let main = "\n\nmod checkout;\nmod posts;\n// It's for all tests, and has more than these need.\n#[allow(dead_code)]\n";
    app.contains("tests/system/main.rs", &[main]);
    app.contains(
        "tests/system/posts.rs",
        &[
            "let post: Post = client.fixture(\"one\").await;",
            "page.fill_in(\"Title\", \"MyString\").await;",
            "page.check(\"Published\").await;",
            "page.fill_in(\"User\", &post.user_id.to_string()).await;",
        ],
    );
    assert_eq!(app.read("Cargo.toml").matches("[[test]]\nname = \"system\"\ntest = false\n").count(), 1);
    let steps = "\n      - run: cargo test --workspace\n      - run: cargo test --workspace --test system\n      - name: ";
    app.contains(".github/workflows/ci.yml", &[steps]);
    app.destroy("system_test checkout");
    app.contains("tests/system/main.rs", &["mod posts;"]);
    app.destroy("scaffold Post");
    assert_eq!(app.files(), before);

    // What somebody has changed stays as it is.
    let workflow = before[".github/workflows/ci.yml"].replace("cargo test", "cargo nextest run");
    std::fs::write(app.root().join(".github/workflows/ci.yml"), &workflow).unwrap();
    app.generate("system_test checkout");
    assert_eq!(app.read(".github/workflows/ci.yml"), workflow);
}

/// What is built for production contains the files of the application, so nothing else is copied.
#[test]
fn programs_contain_their_files() {
    let app = App::called("blog", "");
    app.contains("src/main.rs", &["\n    noolara::run!(blog::application)\n"]);
    app.contains("build.rs", &["[\"app\", \"config\", \"public\", \"vendor\"]"]);
    let docker = app.read("Dockerfile");
    let copied: Vec<_> = docker.lines().filter(|line| line.starts_with("COPY --from")).collect();
    assert_eq!(copied, ["COPY --from=build /app/target/release/blog /usr/local/bin/app"]);
    assert!(docker.contains("\nENV NOOLARA_ENV=production\n"), "for what somebody starts in there by hand");
    app.contains("README.md", &["\ntarget/release/blog db:prepare\n", "\ndocker build -t blog .\n"]);
    assert!(!App::called("blog", "--skip-docker").read("README.md").contains("docker"));

    for example in ["build.rs", "src/main.rs"] {
        assert_eq!(std::fs::read_to_string(Path::new("examples/blog").join(example)).unwrap(), app.read(example), "{example}");
    }
}

#[test]
fn engines() {
    let engine = App::engine("");
    let files = engine.files();
    for path in
        ["build.rs", "app/views/layouts/shop/application.html", "app/javascript/shop/controllers/index.js", "tests/fixtures/shop/.keep"]
    {
        assert!(files.contains_key(path), "{path} is missing in {:?}", files.keys());
    }
    let central = ["Dockerfile", ".dockerignore", "public", "app/views/pwa", "src/db/schema.rs", "config/environments/production.toml"];
    assert!(!files.keys().any(|path| central.iter().any(|start| path.starts_with(start))), "{:?}", files.keys());
    engine.contains("src/lib.rs", &["Engine::new(\"shop\")", "r.mount(\"/shop\", engine());", ".migrations(db::migrate::all())"]);
    engine.contains(
        "Cargo.toml",
        &["default = [\"sqlite\"]\nsqlite = [\"noolara/sqlite\"]", ", default-features = false }", "\n[workspace]\n"],
    );

    // What others see has the name of the engine in front, unless it's in the engine alone.
    engine.generate("model Maker name:string!");
    engine.generate("scaffold Product title:string! maker:references photo:attachment");
    engine.contains("src/models/product.rs", &["#[model(namespace = \"shop\")]\npub struct Product {", "pub maker: BelongsTo<Maker>,"]);
    engine.contains("src/models/maker.rs", &["    #[has_many(dependent = \"destroy\")]\n    pub products: HasMany<Product>,"]);
    let migration = engine.migration("create_shop_products");
    for part in
        ["pub struct CreateShopProducts;", "s.create_table(\"shop_products\"", "t.references(\"maker\").foreign_key(\"shop_makers\")"]
    {
        assert!(migration.contains(part), "{part:?} is missing in\n{migration}");
    }
    engine.contains("tests/fixtures/shop/products.yml", &["# The table shop_products in tests", "  maker: one\n"]);
    engine.contains("src/routes.rs", &["r.resources::<ProductsController>(\"products\");"]);
    engine.contains("src/controllers/products_controller.rs", &["c.path_to(&product)?", "c.path_for(\"products\", &[])?"]);
    engine.contains("app/views/shop/products/index.html", &["new_product_path()", "render(\"product\", product=product)"]);
    engine.contains(
        "tests/app/products_controller.rs",
        &["use shop::models::Product;", ".get(\"/shop/products\")", "\"/shop/products/{}/edit\""],
    );

    engine.generate("migration AddPriceToProducts price:decimal");
    assert!(engine.migration("add_price_to_products").contains("s.add_column(\"shop_products\", \"price\""));
    engine.generate("migration AddColorToShopProducts color:string");
    assert!(engine.migration("add_color_to_shop_products").contains("s.add_column(\"shop_products\", \"color\""));
    engine.generate("migration CreateJoinTableProductsMakers products makers");
    let table = "s.create_table(\"shop_makers_shop_products\", |t| {
            t.without_id();
            t.references(\"maker\").foreign_key(\"shop_makers\").not_null();
            t.references(\"product\").foreign_key(\"shop_products\").not_null();
            t.index(&[\"maker_id\", \"product_id\"], true);
        });";
    let migration = engine.migration("create_join_table_products_makers");
    assert!(migration.contains(table), "{migration}");
    engine.generate("scaffold Note about:references{product,maker}");
    engine.contains("app/views/shop/notes/_form.html", &["f.select(\"about_type\", [\"Shop::Product\", \"Shop::Maker\"])"]);
    engine.contains("tests/fixtures/shop/notes.yml", &["  about: one (Shop::Product)\n"]);

    engine.generate("job Cleanup --queue=low");
    engine
        .contains("src/jobs/cleanup_job.rs", &["fn job_name() -> String {\n        \"Shop::CleanupJob\".into()\n    }\n\n    fn queue()"]);
    engine.generate("channel Chat speak");
    engine.contains(
        "src/channels/chat_channel.rs",
        &["\"Shop::ChatChannel\".into()", "stream_from(\"shop_chat\")", "broadcast(\"shop_chat\""],
    );
    engine.contains("app/javascript/shop/channels/chat_channel.js", &["from \"shop/channels/consumer\"", "create(\"Shop::ChatChannel\""]);
    engine.contains("app/javascript/shop/channels/index.js", &["import \"shop/channels/chat_channel\""]);
    engine.contains("app/javascript/shop/application.js", &["import \"shop/controllers\"", "import \"shop/channels\""]);
    engine.generate("mailer User welcome");
    engine.contains("src/mailers/user_mailer.rs", &["Mail::render(\"shop/user_mailer/welcome\"", "`shop.user_mailer.welcome.subject`"]);
    engine.contains("src/mailers/mod.rs", &[".mail_preview(\"shop/user_mailer/welcome\""]);
    engine.contains("app/views/shop/user_mailer/welcome.text", &["find me in app/views/shop/user_mailer/welcome.text"]);
    engine.generate("task reports send");
    engine.contains("src/tasks/mod.rs", &[".task(\"shop:reports:send\", \"Send reports\", reports::send)"]);
    engine.generate("controller Pages about");
    engine.contains("app/views/shop/pages/about.html", &["Find me in app/views/shop/pages/about.html"]);
    engine.contains("tests/app/pages_controller.rs", &[".get(\"/shop/pages/about\")"]);

    for (args, message) in [
        ("authentication", "shop is an engine, and people sign in to the application"),
        ("model Dog name:string --database=animals", "engine"),
    ] {
        let error = engine.try_generate(args).expect_err(args).to_string();
        assert!(error.contains(message), "generate {args}: {error}");
    }
}

#[test]
fn engines_in_applications() {
    let app = App::called("blog", "-d pg --path .");
    let new = |args: &str| new_app(&app.root(), &args.split(' ').map(String::from).collect::<Vec<_>>()).unwrap();
    new("engines/shop --engine --skip-git");
    app.contains("Cargo.toml", &["[dependencies]\nshop = { path = \"engines/shop\", default-features = false }\n"]);
    app.contains("src/routes.rs", &["\n        r.mount(\"/shop\", shop::engine());\n        // noolara:routes"]);
    let docker = "COPY Cargo.toml Cargo.loc[k] ./
COPY engines/shop/Cargo.toml engines/shop/
RUN cd engines/shop && mkdir -p src tests/system && touch src/lib.rs tests/system/main.rs
RUN mkdir -p src";
    app.contains("Dockerfile", &[docker]);
    app.contains(".dockerignore", &["\n/engines/shop/tmp\n/engines/shop/log\n/engines/shop/storage\n"]);
    // It's a part of the workspace, and has the same noolara and kind of database.
    let source = format!("noolara = {{ path = {:?}, default-features = false }}", std::fs::canonicalize(".").unwrap());
    app.contains("engines/shop/Cargo.toml", &["default = [\"postgres\"]", &source]);
    let manifest = app.read("engines/shop/Cargo.toml");
    assert!(!manifest.contains("[workspace]") && !manifest.contains("[profile"), "{manifest}");
    app.contains("engines/shop/README.md", &["shop = { path = \"engines/shop\", default-features = false }"]);
    assert!(!app.root().join("engines/shop/.github").exists());

    // Where noolara is depends on the place.
    let manifest = app.read("Cargo.toml").replace(&format!("path = {:?}", std::fs::canonicalize(".").unwrap()), "path = \"../noolara\"");
    std::fs::write(app.root().join("Cargo.toml"), &manifest).unwrap();
    new("engines/my-shop --engine --skip-git --api -d mysql");
    app.contains("engines/my-shop/Cargo.toml", &["noolara = { path = \"../../../noolara\", default", "default = [\"mysql\"]"]);
    app.contains("src/routes.rs", &["r.mount(\"/shop\", shop::engine());\n        r.mount(\"/my_shop\", my_shop::engine());\n"]);
    let in_workspace =
        manifest.replace("path = \"../noolara\"", "workspace = true").replace(", default-features = false, features = [\"postgres\"]", "");
    std::fs::write(app.root().join("Cargo.toml"), &in_workspace).unwrap();
    new("engines/cms --engine --skip-git");
    app.contains("engines/cms/Cargo.toml", &["\nnoolara = { workspace = true }\n"]);
}

#[test]
fn several_generators_get_along() {
    let app = App::new("");
    app.generate("scaffold Post title:string! body:text");
    let before = app.files();
    app.generate("scaffold Comment body:text! post:references");
    app.contains("src/routes.rs", &["r.resources::<PostsController>(\"posts\");", "r.resources::<CommentsController>(\"comments\");"]);
    app.contains("src/models/mod.rs", &["mod comment;", "mod post;", "pub use comment::Comment;", "pub use post::Post;"]);
    app.destroy("scaffold Comment");
    assert_eq!(app.files(), before);
}

#[test]
fn controllers_get_more_actions() {
    let app = App::new("");
    let before = app.files();
    app.generate("controller Pages about --no-test");
    let after = app.files();
    app.generate("controller Pages contact about");
    let controller = app.read("src/controllers/pages_controller.rs");
    assert_eq!(files::functions_in(&controller, Some("impl PagesController {")), ["home", "about", "contact"]);
    let routes = "        r.controller::<PagesController>(|r| {
            r.root(PagesController::home);
            r.get(\"/pages/about\", PagesController::about).name(\"pages_about\");
            r.get(\"/pages/contact\", PagesController::contact).name(\"pages_contact\");
        });
        // noolara:routes
";
    app.contains("src/routes.rs", &[routes]);
    let tests = app.read("tests/app/pages_controller.rs");
    assert_eq!(files::functions_in(&tests, None), ["home", "contact", "about"]);

    app.destroy("controller Pages contact");
    app.contains("tests/app/pages_controller.rs", &["fn about()"]);
    app.generate("controller Pages about");
    app.destroy("controller Pages about --no-test");
    assert_eq!(app.files().len(), before.len());
    assert_eq!(app.read("src/routes.rs"), before["src/routes.rs"]);
    assert_ne!(after["src/routes.rs"], before["src/routes.rs"]);
    // Without names, everything goes.
    app.destroy("controller Pages");
    assert!(!app.root().join("app/views/pages").exists() && !app.root().join("src/controllers/pages_controller.rs").exists());
    assert!(!app.read("src/controllers/mod.rs").contains("pages"));
}

#[test]
fn models_and_migrations() {
    let app = App::new("");
    app.generate(
        "model Post title:string{40}! slug:string:uniq views:integer price:decimal{10,2} user:references published_at:datetime:index",
    );
    app.contains("src/models/post.rs", &["pub struct Post", "pub title: String", "pub user_id: i64", "pub user: BelongsTo<User>"]);
    let migration = app.migration("create_posts");
    for part in [
        "pub struct CreatePosts;",
        "s.create_table(\"posts\", |t| {",
        "t.string(\"title\").limit(40).not_null();",
        "t.decimal(\"price\").precision(10, 2);",
        "t.references(\"user\").not_null();",
        "t.timestamps();",
    ] {
        assert!(migration.contains(part), "{part:?} is missing in\n{migration}");
    }

    app.generate("migration AddPhoneToUsers phone:string:index");
    assert!(app.migration("add_phone_to_users").contains("s.add_column(\"users\", \"phone\""));
    app.generate("migration RemoveViewsFromPosts views:integer");
    assert!(app.migration("remove_views_from_posts").contains("s.remove_column"));
    app.generate("migration CreateJoinTablePostsTags posts tags");
    assert!(app.migration("create_join_table_posts_tags").contains("s.create_join_table(\"posts\", \"tags\")"));
    // All of them are listed, the oldest first.
    let list = app.read("src/db/migrate/mod.rs");
    let listed: Vec<&str> = list.lines().filter_map(|line| line.trim().strip_prefix("Box::new(")?.split("::").next()).collect();
    assert_eq!(listed.len(), 4, "{list}");
    assert!(listed.is_sorted() && listed.windows(2).all(|pair| pair[0] != pair[1]), "{listed:?}");
}

#[test]
fn other_databases() {
    let app = App::new("");
    let before = app.files();
    app.generate("scaffold Dog name:string! --database animals");
    app.generate("migration AddAgeToDogs age:integer --database=animals");
    app.generate("model Post title:string --database=primary");
    app.contains("src/controllers/dogs_controller.rs", &["dog.save(c.db_of(\"animals\")?)", "Dog::find(c.db_of(\"animals\")?, c.id()?)"]);
    app.contains("tests/app/dogs_controller.rs", &["Dog::count(client.app().db_of(\"animals\").unwrap())"]);
    app.contains("tests/fixtures/animals/dogs.yml", &["one:"]);
    app.contains("src/db/mod.rs", &["pub mod animals_migrate;\npub mod animals_schema;\npub mod migrate;\npub mod schema;"]);
    app.contains("src/db/animals_migrate/mod.rs", &["_create_dogs::CreateDogs),", "_add_age_to_dogs::AddAgeToDogs),"]);
    assert_eq!(app.read("src/db/animals_schema.rs"), app.read("src/db/schema.rs"));
    app.generate("model Rose --database=plants");
    let all = ".migrations(db::migrate::all())
        .schema(db::schema::define)
        .migrations_of(\"plants\", db::plants_migrate::all())
        .schema_of(\"plants\", db::plants_schema::define)
        .migrations_of(\"animals\", db::animals_migrate::all())
        .schema_of(\"animals\", db::animals_schema::define)
        .seeds(";
    app.contains("src/lib.rs", &[all]);
    assert!(app.migration("create_posts").contains("posts"));

    app.destroy("scaffold Dog --database=animals");
    app.contains("src/lib.rs", &["animals_migrate"]);
    app.destroy("migration AddAgeToDogs --database=animals");
    assert!(!app.read("src/lib.rs").contains("animals") && !app.root().join("src/db/animals_migrate").exists());
    app.destroy("model Rose --database=plants");
    app.destroy("model Post");
    assert_eq!(app.files(), before);

    // Applications without a file for the schema don't get one for other databases.
    std::fs::remove_file(app.root().join("src/db/schema.rs")).unwrap();
    let main = app.read("src/lib.rs").replace("        .schema(db::schema::define)\n", "");
    std::fs::write(app.root().join("src/lib.rs"), &main).unwrap();
    app.generate("model Dog name:string --database animals");
    let registered = ".migrations(db::migrate::all())\n        .migrations_of(\"animals\", db::animals_migrate::all())\n        .seeds(";
    app.contains("src/lib.rs", &[registered]);
    app.destroy("model Dog --database animals");
    assert_eq!(app.read("src/lib.rs"), main);
}

/// So that the first `db:migrate` changes nothing if there are no tables yet.
#[test]
#[cfg(feature = "sqlite")]
fn the_schema_of_a_new_application() {
    use crate::record::{Db, Migrator};
    let empty = async {
        let db = Db::memory().await?;
        Migrator::new(&db, &[]).dump_schema().await
    };
    let empty = tokio::runtime::Runtime::new().unwrap().block_on(empty).unwrap();
    for (options, dialect) in [("", "Sqlite"), ("-d postgres", "Postgres"), ("-d mysql --api", "MySql")] {
        assert_eq!(App::new(options).read("src/db/schema.rs"), empty.replace("Sqlite", dialect), "{options}");
    }
}

#[test]
fn parents_know_their_children() {
    let app = App::new("");
    app.generate("model Comment post:references body:text");
    app.generate("model Post title:string");
    app.contains(
        "src/models/post.rs",
        &["    #[has_many(dependent = \"destroy\")]\n    pub comments: HasMany<Comment>,\n    pub created_at"],
    );
    app.generate("model Cover post:references:uniq category:references");
    app.contains(
        "src/models/post.rs",
        &["use super::{Comment, Cover};", "#[has_one(dependent = \"destroy\")]\n    pub cover: HasOne<Cover>,"],
    );
    app.generate("model Category name:string category:references");
    app.contains("src/models/category.rs", &["pub covers: HasMany<Cover>,", "pub category: BelongsTo<Category>,"]);
    assert!(!app.read("src/models/category.rs").contains("HasMany<Category>"));
    app.destroy("model Cover");
    let post = app.read("src/models/post.rs");
    assert!(post.contains("use super::Comment;") && !post.contains("Cover"), "{post}");
    assert!(!app.read("src/models/category.rs").contains("Cover"));
}

#[test]
fn references_to_models_with_other_names() {
    let app = App::new("");
    app.generate("model User name:string");
    let before = app.files();
    // Whichever is there first, both know each other in the end.
    app.generate("model Comment body:text commentable:references{post,photo} author:references{user}");
    app.generate("model Photo caption:string --primary-key-type uuid");
    app.generate("model Post title:string cover:references{photo}:uniq");
    let comment = "use super::{Photo, Post, User};
use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Comment {
    pub id: Id,
    pub body: String,
    pub commentable_type: String,
    pub commentable_id: i64,
    #[belongs_to(polymorphic)]
    pub commentable: BelongsTo<Commentable>,
    pub author_id: i64,
    pub author: BelongsTo<User>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Comment {}

/// The models behind `Comment::commentable`.
#[derive(Polymorphic, Debug, Clone, Serialize)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
pub enum Commentable {
    Post(Post),
    Photo(Photo),
}
";
    assert_eq!(app.read("src/models/comment.rs"), comment);
    app.contains("src/models/mod.rs", &["pub use comment::Comment;\npub use comment::Commentable;\n"]);
    let comments = "    #[has_many(as = \"commentable\", dependent = \"destroy\")]\n    pub comments: HasMany<Comment>,\n";
    app.contains("src/models/post.rs", &[comments, "pub cover_id: Uuid,", "pub cover: BelongsTo<Photo>,"]);
    app.contains(
        "src/models/photo.rs",
        &[comments, "#[has_one(foreign_key = \"cover_id\", dependent = \"destroy\")]\n    pub post: HasOne<Post>,"],
    );
    app.contains(
        "src/models/user.rs",
        &["    #[has_many(foreign_key = \"author_id\", dependent = \"destroy\")]\n    pub comments: HasMany<Comment>,\n"],
    );
    app.contains("tests/fixtures/comments.yml", &["one:\n  body: MyText\n  commentable: one (Post)\n  author: one\n"]);
    let migration = app.migration("create_comments");
    assert!(migration.contains("t.references(\"commentable\").polymorphic().not_null();"), "{migration}");
    assert!(migration.contains("t.references(\"author\").foreign_key(\"users\").not_null();"), "{migration}");

    // Now it's known that photos have UUIDs, and one column has to do for both.
    app.generate("scaffold Like liked:references{post,photo}");
    app.contains("src/models/like.rs", &["pub liked_id: String,"]);
    assert!(app.migration("create_likes").contains(".polymorphic().of_type(ColumnType::String(None)).not_null();"));
    app.contains(
        "app/views/likes/_form.html",
        &["{{ f.select(\"liked_type\", [\"Post\", \"Photo\"]) }}", "{{ f.text_field(\"liked_id\") }}"],
    );

    // Nobody has to remember the fields to take it back.
    for args in ["scaffold Like", "model Post", "model Photo", "model Comment"] {
        app.destroy(args);
    }
    assert_eq!(app.files(), before);

    // One can lead to the same model in several ways.
    app.generate("model Letter sender:references{user,team} receiver:references{user,team} author:references{user}");
    app.generate("model Team name:string");
    app.contains("src/models/letter.rs", &["pub enum Sender {\n    User(User),\n    Team(Team),\n}", "pub enum Receiver {"]);
    for path in ["src/models/user.rs", "src/models/team.rs"] {
        app.contains(path, &["    #[has_many(as = \"sender\", dependent = \"destroy\")]\n    pub letters: HasMany<Letter>,\n"]);
        assert_eq!(app.read(path).matches("HasMany<Letter>").count(), 1);
    }
    app.destroy("model Letter");
    app.destroy("model Team");
    assert_eq!(app.files(), before);

    app.generate("model Comment commentable:references{post,photo}");
    for (args, message) in [
        ("model Reaction commentable:references{post,photo}", "there is one already in src/models/mod.rs: pub use comment::Commentable;"),
        ("model Owner owner:references{user,team}", "an enum Owner, but that is one of the models"),
        ("model Pet owner:references{user,owner}", "an enum Owner, but that is one of the models"),
        ("model Pet record:references{user,team}", "an enum Record, but the code around it uses another one"),
    ] {
        let error = app.try_generate(args).expect_err(args).to_string();
        assert!(error.contains(message), "generate {args}: {error}");
    }
}

#[test]
fn texts_come_with_an_editor() {
    let app = App::new("");
    let before = app.files();
    app.generate("model Note body:rich_text");
    app.contains("src/models/note.rs", &["pub body: HasRichText,"]);
    app.destroy("model Note");
    assert_eq!(app.files(), before);

    app.generate("scaffold Post title:string! body:rich_text! cover:attachment");
    app.contains("src/models/post.rs", &["    #[validates(presence)]\n    pub body: HasRichText,"]);
    assert!(!app.migration("create_posts").contains("body") && !app.read("tests/fixtures/posts.yml").contains("body"));
    app.contains("src/controllers/posts_controller.rs", &["Post::query().includes(\"body, cover\").find(c.db()?", "\"body\""]);
    app.contains("app/views/posts/_form.html", &["{{ f.rich_text_area(\"body\") }}"]);
    app.contains("app/views/posts/_post.html", &["  <div>\n    <strong>Body:</strong>\n    {{ post.body }}\n  </div>\n"]);
    app.contains("tests/app/posts_controller.rs", &["(\"post[body]\", \"<p>MyText</p>\")"]);
    app.contains("app/javascript/application.js", &["import \"controllers\"\nimport \"trix\"\nimport \"@rails/actiontext\"\n"]);
    let styles = "    {{ stylesheet_link_tag(\"trix\", \"rich_text\", data_turbo_track=\"reload\") }}
    {{ stylesheet_link_tag(\"application\", data_turbo_track=\"reload\") }}\n";
    app.contains("app/views/layouts/application.html", &[styles]);
    app.contains("app/views/rich_text/_text.html", &["trix-content"]);

    // It stays for the other models.
    app.destroy("scaffold Post");
    let after = app.files();
    app.generate("scaffold Article body:rich_text");
    app.destroy("scaffold Article");
    assert_eq!(app.files(), after);
    app.destroy("rich_text");
    assert_eq!(app.files(), before);

    let app = App::new("--api");
    app.generate("scaffold Post body:rich_text");
    app.contains("src/controllers/posts_controller.rs", &["Post::query().includes(\"body\")"]);
    assert!(app.try_generate("rich_text").unwrap_err().to_string().contains("there is no app/javascript/application.js"));
}

#[test]
fn mistakes_are_explained() {
    let app = App::new("");
    for (args, message) in [
        ("scafold Post", "did you mean scaffold?"),
        ("model", "a name is missing"),
        ("model Post title:strin", "string"),
        ("model Post --apii", "model has no option --apii"),
        ("model admin/post title:string", "AdminPost"),
        ("model Self", "Self"),
        ("stimulus clipboard copy", "stimulus doesn't know what to do with copy"),
        ("authentication User", "doesn't know what to do with User"),
        ("job Resize photo:attachment", "photo can't be a field of a job"),
        ("job Publish body:rich_text", "body can't be a field of a job"),
    ] {
        let error = app.try_generate(args).expect_err(args).to_string();
        assert!(error.contains(message), "generate {args}: {error}");
    }
    let nowhere = tempfile::tempdir().unwrap();
    let error = generate(nowhere.path(), &["model".into(), "Post".into()]).unwrap_err().to_string();
    assert!(error.contains("isn't the directory of a noolara application"), "{error}");
}

#[test]
fn jobs_know_what_they_need() {
    let app = App::new("");
    app.generate("job SendInvoice order:references copies:integer note:text at:datetime");
    app.contains(
        "src/jobs/send_invoice_job.rs",
        &[
            "/// Have it done with `SendInvoiceJob { .. }.perform_later().await?`.",
            "pub struct SendInvoiceJob {\n    pub order_id: i64,\n    pub copies: i64,\n    pub note: String,\n    pub at: DateTime<Utc>,\n}\n",
        ],
    );
    app.generate("job Cleanup");
    app.contains("src/jobs/cleanup_job.rs", &["`CleanupJob {}.perform_later()", "CleanupJob {\n    // What it needs to know"]);
}

#[test]
fn the_first_mailbox_is_connected_with_the_application() {
    let app = App::new("--api");
    let before = app.files();
    app.generate("mailbox replies");
    app.contains("src/lib.rs", &["pub mod mailboxes;\npub mod mailers;", "mailers::register)\n        .include(mailboxes::register)\n"]);
    app.generate("mailbox SupportMailbox --no-test");
    app.contains(
        "src/mailboxes/mod.rs",
        &[
            "mod replies_mailbox;\nmod support_mailbox;\n",
            "    app.mailbox::<RepliesMailbox>(\"replies\").mailbox::<SupportMailbox>(\"support\")\n",
        ],
    );
    app.contains("tests/app/replies_mailbox.rs", &["replies@example.com"]);
    app.destroy("mailbox replies");
    app.contains("src/lib.rs", &["mailboxes::register"]);
    // Somebody has written this, and it may be all that there is.
    let change = |from: &str, to: &str| {
        let text = app.read("src/mailboxes/mod.rs").replace(from, to);
        std::fs::write(app.root().join("src/mailboxes/mod.rs"), text).unwrap();
    };
    change("    app.", "    app.mailbox::<Rest>(\"*\").");
    app.destroy("mailbox support");
    app.contains("src/mailboxes/mod.rs", &["    app.mailbox::<Rest>(\"*\")\n"]);
    change(".mailbox::<Rest>(\"*\")", "");
    app.destroy("mailbox support");
    assert_eq!(app.files(), before);
}

#[test]
fn settings_and_templates_of_the_application() {
    let app = App::new("--api");
    app.contains("config/settings.toml", &["[generators]", "api = true"]);
    app.generate("scaffold Post title:string!");
    assert!(!app.root().join("app/views/posts").exists());
    app.contains("src/controllers/posts_controller.rs", &["c.json("]);

    let settings = app.read("config/settings.toml").replace("api = true", "primary_key_type = \"uuid\"\nfixture = false");
    std::fs::write(app.root().join("config/settings.toml"), settings).unwrap();
    app.generate("model Note text:text");
    app.contains("src/models/note.rs", &["pub id: Id<Uuid>"]);
    assert!(!app.root().join("tests/fixtures/notes.yml").exists());

    std::fs::create_dir_all(app.root().join("lib/templates/model")).unwrap();
    std::fs::write(app.root().join("lib/templates/model/model.rs.tt"), "// A <%= class %> of our own\n").unwrap();
    app.generate("model Thing");
    app.contains("src/models/thing.rs", &["// A Thing of our own"]);

    std::fs::write(app.root().join("config/settings.toml"), "[generators]\nfixtures = false\n").unwrap();
    assert!(app.try_generate("model Other").unwrap_err().to_string().contains("there is no fixtures, only"));
}

#[test]
fn helps() {
    let help = help();
    for generator in GENERATORS {
        assert!(help.contains(generator.name));
        let own = generator.help();
        assert!(own.starts_with(&format!("Usage: noolara generate {}", generator.name)), "{own}");
        for option in generator.options {
            assert!(OPTIONS.iter().any(|known| known.name == *option), "{option}");
        }
    }
}
