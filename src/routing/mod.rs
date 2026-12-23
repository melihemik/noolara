//! The routing DSL (`config/routes.rb`): `root`, verbs, `resources`, `resource`,
//! `namespace`, `scope`, `member`/`collection`, redirects, named routes and path helpers.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! struct PostsController;
//! impl Controller for PostsController {}
//! impl Resource for PostsController {
//!     async fn index(c: Context) -> noolara::Result<Response> { c.render("posts/index", ()) }
//! }
//! struct CommentsController;
//! impl Controller for CommentsController {}
//! impl Resource for CommentsController {}
//!
//! async fn about(_c: Context) -> noolara::Result<Response> { Ok(Response::text("about")) }
//! async fn publish(_c: Context) -> noolara::Result<Response> { Ok(Response::redirect("/posts")) }
//!
//! fn routes(r: &mut Router) {
//!     r.root(about);
//!     r.get("/about", about).name("about");
//!     r.resources_with::<PostsController>("posts", ResourceOptions::default(), |r| {
//!         r.resources::<CommentsController>("comments");
//!         r.member(|m| { m.post("publish", publish); });
//!     });
//!     r.namespace("admin", |r| { r.resources::<PostsController>("posts"); });
//! }
//! ```
//!
//! Paths can have dynamic segments (`/posts/:id`), segments that take the rest of the path
//! (`/files/*path`), parts that may be missing (`(/:locale)/about`) and any mix with fixed text
//! (`/@:name`, `/:file.:extension`).

mod pattern;
mod resources;
mod router;
mod table;

pub use crate::http::url::with_query;
pub use resources::ResourceOptions;
pub use router::{RouteRef, Router, ScopeOptions};
pub use table::{PathArgs, Route, RouteMatch, RouteTable};
pub(crate) use table::{describe, describe_expanded};

use crate::controller::Context;
use crate::error::Result;
use crate::http::{Request, Response};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// A boxed, `Send` future.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// A request handler.
pub type Handler = Arc<dyn Fn(Context) -> BoxFuture<Result<Response>> + Send + Sync>;

/// Turn an `async fn(Context) -> Result<Response>` into a [`Handler`].
pub fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(Context) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Response>> + Send + 'static,
{
    Arc::new(move |c| Box::pin(f(c)))
}

/// Something that a request must fulfill besides its path.
#[derive(Clone)]
struct Condition {
    /// How it's shown in the list of routes.
    label: Option<String>,
    check: Arc<dyn Fn(&Request) -> bool + Send + Sync>,
}

impl Condition {
    fn new(label: Option<String>, check: impl Fn(&Request) -> bool + Send + Sync + 'static) -> Self {
        Condition { label, check: Arc::new(check) }
    }

    fn host(host: &str) -> Self {
        let host = host.to_ascii_lowercase();
        Condition::new(Some(format!("host: {host}")), move |request| request.host_name() == host)
    }

    fn subdomain(subdomain: &str) -> Self {
        let subdomain = subdomain.to_ascii_lowercase();
        Condition::new(Some(format!("subdomain: {subdomain}")), move |request| request.subdomain() == subdomain)
    }
}

#[cfg(test)]
mod tests;
