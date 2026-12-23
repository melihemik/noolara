//! ActionController: the per-request [`Context`] (params, session, flash, cookies,
//! rendering, redirects) and the [`Controller`] / [`Resource`] traits with
//! `before_action`, `around_action`, `after_action` and `rescue_from` hooks.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! pub struct PostsController;
//!
//! impl Controller for PostsController {
//!     async fn before_action(c: &mut Context) -> noolara::Result<()> {
//!         if c.action_in(&["new", "create", "edit", "update", "destroy"]) && c.session_get::<i64>("user_id").is_none() {
//!             return Err(Error::halt(Response::redirect("/login").alert("Please sign in")));
//!         }
//!         Ok(())
//!     }
//! }
//!
//! impl Resource for PostsController {
//!     async fn index(c: Context) -> noolara::Result<Response> {
//!         let posts: Vec<serde_json::Value> = vec![];
//!         c.render("posts/index", context! { posts })
//!     }
//! }
//! ```
//!
//! Controllers don't inherit from each other. What several have in common goes into a controller
//! that surrounds them in the routes, see [`Router::controller`](crate::routing::Router::controller).

mod authentication;
mod caching;
mod context;
mod respond;
mod streaming;

pub use caching::CacheKey;
pub use context::Context;
pub(crate) use context::{RequestState, Target, request_id};
pub use respond::RespondTo;
pub use streaming::Event;

use crate::error::{Error, Result};
use crate::http::Response;
use crate::monitoring;
use crate::routing::Handler;
use crate::support::underscore;
use serde_json::json;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

/// The layout around the pages of a controller, in `app/views/layouts/`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Layout {
    /// That of the surrounding controller, or else `views.default_layout` of the configuration.
    #[default]
    Inherit,
    Named(&'static str),
    /// Pages are complete without one.
    None,
}

/// A controller: filters, layout and error handling shared by its actions.
pub trait Controller: Send + Sync + 'static {
    /// Name used in logs, `routes` output and for translations: `posts` for `PostsController`, and
    /// `admin/posts` if it is in the module `controllers::admin`.
    fn controller_name() -> String {
        default_controller_name(std::any::type_name::<Self>())
    }

    /// `layout "admin"`
    fn layout() -> Layout {
        Layout::Inherit
    }

    /// `skip_forgery_protection` (APIs, webhooks).
    fn skip_forgery_protection() -> bool {
        false
    }

    /// Runs before every action; return `Err(Error::halt(response))` to stop the chain.
    fn before_action(_c: &mut Context) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Runs around every action, between `before_action` and `after_action`.
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// struct PostsController;
    /// impl Controller for PostsController {
    ///     async fn around_action(c: Context, action: Next) -> noolara::Result<Response> {
    ///         let started = std::time::Instant::now();
    ///         let response = action(c).await?;
    ///         log::info!("it took {:?}", started.elapsed());
    ///         Ok(response)
    ///     }
    /// }
    /// ```
    fn around_action(c: Context, action: Handler) -> impl Future<Output = Result<Response>> + Send {
        action(c)
    }

    /// Runs after a successful action and may change the response.
    fn after_action(_c: &Context, response: Response) -> impl Future<Output = Result<Response>> + Send {
        async move { Ok(response) }
    }

    /// `rescue_from` – turn errors of filters and actions into responses. Return the error to
    /// leave it to the surrounding controller and, finally, the app.
    fn rescue_from(_c: &Context, error: Error) -> impl Future<Output = Result<Response>> + Send {
        async move { Err(error) }
    }
}

async fn action_missing(c: Context, action: &'static str) -> Result<Response> {
    drop(c);
    Err(Error::ActionNotFound(action.to_string()))
}

/// The seven RESTful actions. Unimplemented actions respond with 404.
pub trait Resource: Controller {
    fn index(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "index")
    }
    fn show(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "show")
    }
    fn new(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "new")
    }
    fn create(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "create")
    }
    fn edit(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "edit")
    }
    fn update(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "update")
    }
    fn destroy(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "destroy")
    }
}

/// `blog::controllers::PostsController` -> `posts`, and
/// `blog::controllers::admin::posts_controller::PostsController` -> `admin/posts`.
pub fn default_controller_name(type_name: &str) -> String {
    let (module, name) = type_name.rsplit_once("::").unwrap_or(("", type_name));
    let name = underscore(name.strip_suffix("Controller").unwrap_or(name));
    let mut modules = modules_of_controllers(module).unwrap_or_default();
    // The file of the controller itself.
    modules.pop_if(|file| *file == name || file.strip_suffix("_controller") == Some(&name));
    modules.push(&name);
    modules.join("/")
}

/// The modules below `controllers`.
pub(crate) fn modules_of_controllers(module: &str) -> Option<Vec<&str>> {
    let modules: Vec<&str> = module.split("::").collect();
    let start = modules.iter().rposition(|module| *module == "controllers")?;
    Some(modules[start + 1..].to_vec())
}

/// Surround an action with the filters of controller `C`.
pub(crate) fn wrap_action<C: Controller>(action: Handler) -> Handler {
    Arc::new(move |mut c: Context| {
        let action = action.clone();
        Box::pin(async move {
            match filter::<C>(&mut c, action).await {
                Err(error) if !matches!(error, Error::Halt(_)) => C::rescue_from(&c, error).await,
                answered => answered,
            }
        })
    })
}

async fn filter<C: Controller>(c: &mut Context, action: Handler) -> Result<Response> {
    c.protect_from_forgery()?;
    let started = Instant::now();
    if let Err(error) = C::before_action(c).await {
        if matches!(error, Error::Halt(_)) {
            monitoring::publish("halted_callback.controller", started, None, || json!({ "controller": C::controller_name() }));
        }
        return Err(error);
    }
    let response = C::around_action(c.clone(), action).await?;
    C::after_action(c, response).await
}

/// The innermost part, right around an action.
///
/// An action that halts has given its answer, so `after_action` follows as usual. When a
/// `before_action` halts, it doesn't.
pub(crate) fn settle(action: Handler) -> Handler {
    Arc::new(move |c: Context| {
        // There may have been no controller that did it.
        let is_genuine = c.protect_from_forgery();
        let action = action.clone();
        Box::pin(async move {
            is_genuine?;
            match action(c).await {
                Err(Error::Halt(response)) => Ok(*response),
                answer => answer,
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(default_controller_name("app::controllers::PostsController"), "posts");
        assert_eq!(default_controller_name("BlogPostsController"), "blog_posts");
        assert_eq!(default_controller_name("Sessions"), "sessions");
        assert_eq!(default_controller_name("app::controllers::posts_controller::PostsController"), "posts");
        assert_eq!(default_controller_name("app::controllers::admin::posts_controller::PostsController"), "admin/posts");
        assert_eq!(default_controller_name("app::controllers::api::v1::PostsController"), "api/v1/posts");
        assert_eq!(default_controller_name("app::web::PostsController"), "posts");
    }
}
