//! Parts of an application that come from other crates (Rails engines): a shop, a forum, or pages
//! for those who look after a site. An engine brings its routes, controllers, models, templates,
//! styles, jobs and translations along, and an application takes all of it with one line:
//!
//! ```
//! # mod shop { pub fn engine() -> noolara::app::Engine { noolara::app::Engine::new("shop") } }
//! use noolara::prelude::*;
//!
//! pub fn draw(r: &mut Router) {
//!     r.mount("/shop", shop::engine());
//! }
//! ```
//!
//! Its pages are at `/shop` then, and `db:migrate` makes its tables.
//!
//! # Making one
//!
//! ```text
//! noolara new shop --engine
//! cd shop
//! noolara generate scaffold Product name:string! price:decimal
//! noolara db:prepare
//! noolara server                  # http://localhost:3000/shop/products
//! ```
//!
//! There is a small application around the engine, which only mounts it. That's what the server
//! shows, and what its tests use. Everything that is generated there belongs to the engine.
//!
//! An engine can also be a way to divide a large application. `noolara new engines/shop --engine` in
//! the directory of one makes an engine there, and adds it to the `Cargo.toml` and `src/routes.rs` of
//! the application.
//!
//! # What an engine consists of
//!
//! ```
//! # mod routes { pub fn draw(_: &mut noolara::prelude::Router) {} }
//! # mod db {
//! #     pub mod migrate { pub fn all() -> Vec<Box<dyn noolara::record::Migration>> { Vec::new() } }
//! #     pub mod seeds { pub async fn run(_: noolara::prelude::App) -> noolara::Result<()> { Ok(()) } }
//! # }
//! # mod jobs { pub fn register(app: noolara::prelude::Application) -> noolara::prelude::Application { app } }
//! use noolara::app::Engine;
//!
//! pub fn engine() -> Engine {
//!     Engine::new("shop")
//!         .files(noolara::files!())
//!         .routes(routes::draw)
//!         .migrations(db::migrate::all())
//!         .seeds(db::seeds::run)
//!         .include(jobs::register)
//! }
//! ```
//!
//! [`files!`](crate::files) are those in `app`, `vendor` and `config`. A program that is built with
//! `--release` contains them. [`include`](Engine::include) is for everything else that can be added
//! to an [`Application`]: jobs, channels, helpers, tasks, or another engine that this one needs.
//!
//! The application has products too, maybe, and so has another engine. That's why the name of an
//! engine is a part of the names of its things:
//!
//! | | In an application | In the engine `shop` |
//! |---|---|---|
//! | Templates | `app/views/products/show.html` | `app/views/shop/products/show.html` |
//! | Layouts | `app/views/layouts/application.html` | `app/views/layouts/shop/application.html` |
//! | Styles | `app/assets/stylesheets/application.css` | `app/assets/stylesheets/shop/application.css` |
//! | Scripts | `app/javascript/application.js` | `app/javascript/shop/application.js` |
//! | Translations | `products.show.title` | `shop.products.show.title` |
//! | Models | `Product` | `Shop::Product`, with `#[model(namespace = "shop")]` |
//! | Tables | `products` | `shop_products` |
//!
//! Its own code hardly ever has to say it. In the engine, `c.render("show", ..)`,
//! `render("product", product=product)`, `stylesheet_link_tag("application")` and `t(".title")` find
//! what belongs to the engine. If it has no such thing, they find that of the application, and so an
//! engine without a layout looks like the rest of the site.
//!
//! Jobs and channels are known by the names of their types. If others could have the same ones,
//! [`job_name`](crate::jobs::Job::job_name) and
//! [`channel_name`](crate::cable::Channel::channel_name) say what they are called:
//! `Shop::CleanupJob`.
//!
//! # Paths
//!
//! An engine doesn't know where it is. In its templates and controllers, `products_path()` and
//! `c.path_for("products", &[])` lead to its own pages, wherever that is. Everything else has a name
//! in front:
//!
//! | | In templates | In controllers |
//! |---|---|---|
//! | A page of the engine, for the application | `shop.products_path()` | `c.path_for("shop.products", &[])` |
//! | A page of the application, for the engine | `main_app.root_path()` | `c.path_for("main_app.root", &[])` |
//!
//! Records find the way themselves: `link_to(product.name, product)` and `c.path_to(&product)` mean
//! the same everywhere.
//!
//! An engine can be in several places if they have different names:
//! `r.mount("/outlet", shop::engine()).name("outlet")`. Its links stay where the visitor is.
//!
//! # The application has the last word
//!
//! Its files take the place of those of an engine that have the same name. To change what a product
//! looks like, write a template `app/views/shop/products/_product.html`. That's the same for layouts,
//! styles, scripts and pictures. A translation in `config/locales` that is there already gets
//! another text, and the others stay.
//!
//! What an application adds itself, such as a helper or [state](Application::manage), counts more
//! than what an engine adds. Among engines, the later one does.
//!
//! # Who is signed in
//!
//! An engine can't know the models of an application. What it needs to know about the visitor is a
//! type of its own, and a controller that surrounds the engine fills it in:
//!
//! ```
//! mod shop {
//!     use noolara::prelude::*;
//!
//!     /// Who is signed in, if the application says so.
//!     #[derive(Debug, Clone)]
//!     pub struct Customer {
//!         pub id: i64,
//!     }
//!
//!     pub struct OrdersController;
//!     impl Controller for OrdersController {}
//!     impl OrdersController {
//!         pub async fn index(c: Context) -> Result<Response> {
//!             let customer = c.local::<Customer>().ok_or(Error::Unauthorized)?;
//!             c.render("index", context! { number => customer.id })
//!         }
//!     }
//! #     pub fn engine() -> noolara::app::Engine { noolara::app::Engine::new("shop") }
//! }
//!
//! # use noolara::prelude::*;
//! # struct User { id: i64 }
//! # async fn current_user(_: &Context) -> Result<Option<User>> { Ok(None) }
//! # struct ApplicationController;
//! impl Controller for ApplicationController {
//!     async fn before_action(c: &mut Context) -> Result<()> {
//!         if let Some(user) = current_user(c).await? {
//!             c.set_local(shop::Customer { id: user.id });
//!         }
//!         Ok(())
//!     }
//! }
//!
//! pub fn draw(r: &mut Router) {
//!     r.controller::<ApplicationController>(|r| {
//!         r.mount("/shop", shop::engine());
//!     });
//! }
//! ```
//!
//! All filters of this controller apply to the engine, so that one of them can also keep strangers
//! away from the whole of it.
//!
//! # Migrations
//!
//! Those of an engine run together with those of the application, in the order of their versions.
//! The name of the engine is a part of these: `shop.20260101120000`. [`Engine::migrate_after`] is
//! for tables that need others which are newer.
//!
//! * `db:migrate` runs the new ones after an engine was updated, too.
//! * `db:migrate VERSION=shop.20260101120000` takes this engine to a version, and nothing else.
//!   `VERSION=shop.0` removes its tables, which is what to do before the engine is removed.
//! * `src/db/schema.rs` has the tables of engines as well.
//!
//! The seeds of an engine run before those of the application, which can use its records.
//!
//! # Models
//!
//! The application can use them like its own: `BelongsTo<shop::Product>`, with
//! `t.references("product").foreign_key("shop_products")` in the migration.

use super::files::Files;
use super::{App, Application, SeedFn};
use crate::error::Result;
use crate::record::{Migration, Schema};
use crate::routing::Router;
use std::future::Future;
use std::panic::Location;
use std::sync::Arc;

type Draw = Box<dyn FnOnce(&mut Router) + Send>;
type Part = Box<dyn FnOnce(Application) -> Application + Send>;

/// A part of an application that comes from another crate, see [the guide](self).
pub struct Engine {
    name: String,
    /// Where it was made. Another one of the same name is made somewhere else.
    origin: &'static Location<'static>,
    files: Files,
    routes: Vec<Draw>,
    migrations: Vec<Box<dyn Migration>>,
    /// The version of the application after which they run.
    after: Option<String>,
    seeds: Vec<SeedFn>,
    parts: Vec<Part>,
}

impl Engine {
    /// An engine of this name, which is written like `shop` or `help_desk`. The names of its
    /// templates, tables and routes begin with it.
    #[track_caller]
    pub fn new(name: &str) -> Self {
        Engine {
            name: name.to_string(),
            origin: Location::caller(),
            files: Files::default(),
            routes: Vec::new(),
            migrations: Vec::new(),
            after: None,
            seeds: Vec::new(),
            parts: Vec::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its templates, styles, scripts and translations: `.files(noolara::files!())`.
    pub fn files(mut self, files: Files) -> Self {
        self.files = files;
        self
    }

    /// Draw its routes. They begin where the engine is [mounted](Router::mount).
    pub fn routes(mut self, draw: impl FnOnce(&mut Router) + Send + 'static) -> Self {
        self.routes.push(Box::new(draw));
        self
    }

    /// The migrations for its tables. They run together with those of the application.
    pub fn migrations(mut self, migrations: Vec<Box<dyn Migration>>) -> Self {
        self.migrations.extend(migrations);
        self
    }

    /// Run its migrations after this one of the application, except for those that are newer anyway.
    ///
    /// All migrations run in the order of their versions, and those of an engine are often older
    /// than the first one of the application. That's a problem in new databases if its tables refer
    /// to those of the application, such as `users`. So say which migration was the last one when
    /// the engine was added:
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # mod shop { pub fn engine() -> noolara::app::Engine { noolara::app::Engine::new("shop") } }
    /// # fn f(r: &mut Router) {
    /// r.mount("/shop", shop::engine().migrate_after("20260301120000"));
    /// # }
    /// ```
    pub fn migrate_after(mut self, version: &str) -> Self {
        self.after = Some(version.to_string());
        self
    }

    /// What its tables have to begin with. `db:seed` runs this before the seeds of the application.
    pub fn seeds<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(App) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.seeds.push(Arc::new(move |app| Box::pin(f(app))));
        self
    }

    /// Whatever else it adds to the application: jobs, channels, helpers, tasks and more.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # use noolara::app::Engine;
    /// # #[derive(Serialize, Deserialize)] struct ImportJob;
    /// # impl Job for ImportJob { async fn perform(self, _: App) -> Result<()> { Ok(()) } }
    /// pub fn engine() -> Engine {
    ///     Engine::new("shop").include(|app| app.recurring("every day at 5am", ImportJob))
    /// }
    /// ```
    pub fn include(mut self, part: impl FnOnce(Application) -> Application + Send + 'static) -> Self {
        self.parts.push(Box::new(part));
        self
    }

    pub(crate) fn has_routes(&self) -> bool {
        !self.routes.is_empty()
    }

    pub(crate) fn take_routes(&mut self) -> Vec<Draw> {
        std::mem::take(&mut self.routes)
    }

    /// What the application needs of it besides the routes.
    pub(super) fn install(self) -> (Installed, Vec<Box<dyn Migration>>, Vec<Part>) {
        let Engine { name, origin, files, routes: _, migrations, after, seeds, parts } = self;
        let numbered = migrations.into_iter().map(|own| Box::new(Numbered::new(&name, after.clone(), own)) as Box<dyn Migration>);
        let numbered = numbered.collect();
        (Installed { name, origin, files, seeds }, numbered, parts)
    }
}

/// An engine that is in an application.
#[derive(Clone)]
pub(crate) struct Installed {
    pub name: String,
    pub origin: &'static Location<'static>,
    pub files: Files,
    pub seeds: Vec<SeedFn>,
}

impl Installed {
    #[cfg(test)]
    #[track_caller]
    pub fn new(name: &str, files: Files) -> Self {
        Engine::new(name).files(files).install().0
    }
}

/// A migration of an engine, whose version begins with the name of the engine:
/// `shop.20260101120000`. The application can have another one from the same second.
struct Numbered {
    version: String,
    after: Option<String>,
    own: Box<dyn Migration>,
}

impl Numbered {
    fn new(engine: &str, after: Option<String>, own: Box<dyn Migration>) -> Self {
        let version = if own.version().is_empty() { String::new() } else { format!("{engine}.{}", own.version()) };
        Numbered { version, after, own }
    }
}

impl Migration for Numbered {
    fn version(&self) -> &str {
        &self.version
    }

    fn after(&self) -> Option<&str> {
        self.after.as_deref()
    }

    fn name(&self) -> &str {
        self.own.name()
    }

    fn up(&self, schema: &mut Schema) {
        self.own.up(schema);
    }

    fn down(&self, schema: &mut Schema) {
        self.own.down(schema);
    }

    fn transactional(&self) -> bool {
        self.own.transactional()
    }
}
