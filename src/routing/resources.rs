//! RESTful routes: `resources`, `resource`, `member` and `collection`.

use super::pattern::unanchored;
use super::router::{ControllerInfo, Frame, Naming, Router, join_path};
use super::{Handler, handler};
use crate::controller::Resource;
use crate::support::{pluralize, singularize};

/// What has been said about a resource.
#[derive(Debug, Clone, Default)]
struct Options {
    only: Option<Vec<String>>,
    except: Vec<String>,
    path: Option<String>,
    param: Option<String>,
    name: Option<String>,
    singular: Option<String>,
    constraints: Vec<(String, String)>,
    shallow: bool,
}

impl Options {
    fn includes(&self, action: &str) -> bool {
        self.only.as_ref().is_none_or(|only| only.iter().any(|a| a == action)) && !self.except.iter().any(|a| a == action)
    }
}

/// The routes of a resource, from [`Router::resources`] or [`Router::resource`]. They are added at
/// the end of the statement, and until then you can say more about them:
///
/// ```
/// # use noolara::prelude::*;
/// # struct PostsController;
/// # impl Controller for PostsController {}
/// # impl Resource for PostsController {}
/// # struct CommentsController;
/// # impl Controller for CommentsController {}
/// # impl Resource for CommentsController {}
/// fn draw(r: &mut Router) {
///     r.resources::<PostsController>("posts").except(&["destroy"]).param("slug").nested(|r| {
///         r.resources::<CommentsController>("comments").only(&["create", "destroy"]);
///     });
/// }
/// ```
pub struct Resources<'r> {
    router: &'r mut Router,
    name: String,
    add: fn(&mut Router, &str, Options, &mut dyn FnMut(&mut Router)),
    /// Nothing, once the routes are added.
    options: Option<Options>,
}

impl Resources<'_> {
    fn with(mut self, change: impl FnOnce(&mut Options)) -> Self {
        if let Some(options) = &mut self.options {
            change(options);
        }
        self
    }

    /// Routes for these actions, and no others: `only: [:index, :show]`.
    pub fn only(self, actions: &[&str]) -> Self {
        self.with(|options| options.only = Some(actions.iter().map(|s| s.to_string()).collect()))
    }

    /// No routes for these actions: `except: [:destroy]`.
    pub fn except(self, actions: &[&str]) -> Self {
        self.with(|options| options.except = actions.iter().map(|s| s.to_string()).collect())
    }

    /// `path: "articles"` – URL segment differs from the resource name.
    pub fn path(self, path: &str) -> Self {
        self.with(|options| options.path = Some(path.to_string()))
    }

    /// `param: :slug` – name of the identifier segment (default `id`).
    pub fn param(self, param: &str) -> Self {
        self.with(|options| options.param = Some(param.to_string()))
    }

    /// `as: "articles"` – the helpers have another name than the resource.
    pub fn name(self, name: &str) -> Self {
        self.with(|options| options.name = Some(name.to_string()))
    }

    /// The singular of the name, where English rules don't give it: `yazi` for `yazilar`.
    pub fn singular(self, singular: &str) -> Self {
        self.with(|options| options.singular = Some(singular.to_string()))
    }

    /// `constraints: { id: /\d+/ }`
    pub fn constraint(self, param: &str, pattern: &str) -> Self {
        self.with(|options| options.constraints.push((param.to_string(), unanchored(pattern).to_string())))
    }

    /// `shallow: true` – leave the parent out of the paths that a member's own id is enough for:
    /// `/posts/:post_id/comments`, but `/comments/:id`. Also applies to the resources inside.
    pub fn shallow(self) -> Self {
        self.with(|options| options.shallow = true)
    }

    /// Routes inside of the resource: `/posts/:post_id/comments`. This is also the place for
    /// [`Router::member`] and [`Router::collection`].
    pub fn nested(mut self, draw: impl FnOnce(&mut Router)) {
        let mut draw = Some(draw);
        self.add(&mut |r| draw.take().into_iter().for_each(|draw| draw(r)));
    }

    fn add(&mut self, nested: &mut dyn FnMut(&mut Router)) {
        if let Some(options) = self.options.take() {
            (self.add)(self.router, &self.name, options, nested);
        }
    }
}

impl Drop for Resources<'_> {
    fn drop(&mut self) {
        self.add(&mut |_| {});
    }
}

/// The resource that `member` and `collection` are about.
#[derive(Clone)]
pub(super) struct ResourceInfo {
    controller: ControllerInfo,
    member_path: String,
    /// What names of member routes end with: `admin_post`.
    member_name: String,
    collection_path: String,
    collection_name: String,
}

impl Router {
    /// The seven RESTful routes for a resource, see [`Resources`] for what can be different.
    pub fn resources<C: Resource>(&mut self, name: &str) -> Resources<'_> {
        Resources { router: self, name: name.to_string(), add: Router::add_resources::<C>, options: Some(Options::default()) }
    }

    /// A singular resource (`resource :profile`): no index, no `:id`.
    pub fn resource<C: Resource>(&mut self, name: &str) -> Resources<'_> {
        Resources { router: self, name: name.to_string(), add: Router::add_resource::<C>, options: Some(Options::default()) }
    }

    fn add_resources<C: Resource>(&mut self, name: &str, options: Options, nested: &mut dyn FnMut(&mut Router)) {
        let plural = options.name.clone().unwrap_or_else(|| name.replace('-', "_"));
        let singular = options.singular.clone().unwrap_or_else(|| singularize(&plural));
        let segment = options.path.as_deref().unwrap_or(name);
        let param = options.param.as_deref().unwrap_or("id");

        let frame = self.frame();
        let prefix = frame.prefix.clone();
        let here = (frame.path.clone(), prefix.clone());
        let outside = frame.outside.clone().unwrap_or_else(|| here.clone());
        let shallow = frame.shallow || options.shallow;
        // Shallow members are found next to the outermost resource.
        let (member_base, member_prefix) = if shallow { outside.clone() } else { here };
        let index_name = if singular == plural { format!("{prefix}{plural}_index") } else { format!("{prefix}{plural}") };
        let info = ResourceInfo {
            controller: ControllerInfo::of::<C>(),
            member_path: join_path(&member_base, &format!("{segment}/:{param}")),
            member_name: format!("{member_prefix}{singular}"),
            collection_path: join_path(&frame.path, segment),
            collection_name: index_name,
        };
        let new_name = format!("new_{prefix}{singular}");

        let actions: [(&str, &str, Handler); 8] = [
            ("index", "GET", handler(C::index)),
            ("create", "POST", handler(C::create)),
            ("new", "GET", handler(C::new)),
            ("edit", "GET", handler(C::edit)),
            ("show", "GET", handler(C::show)),
            ("update", "PATCH", handler(C::update)),
            ("update", "PUT", handler(C::update)),
            ("destroy", "DELETE", handler(C::destroy)),
        ];
        let change = |frame: &mut Frame| {
            frame.path = String::new();
            frame.add_controller(info.controller.clone());
            frame.constraints.extend(options.constraints.clone());
        };
        self.within(change, |r| {
            for (action, method, handler) in actions.into_iter().filter(|(action, ..)| options.includes(action)) {
                let (path, name) = match action {
                    "index" | "create" => (info.collection_path.clone(), info.collection_name.clone()),
                    "new" => (format!("{}/new", info.collection_path), new_name.clone()),
                    "edit" => (format!("{}/edit", info.member_path), format!("edit_{}", info.member_name)),
                    _ => (info.member_path.clone(), info.member_name.clone()),
                };
                r.add_action(method, &path, handler, action, name);
            }
        });

        // Nested routes: /posts/:post_id/... named post_...
        let nested_param = format!("{singular}_{param}");
        let change = |frame: &mut Frame| {
            frame.path = join_path(&member_base, &format!("{segment}/:{nested_param}"));
            frame.prefix = format!("{member_prefix}{singular}_");
            frame.naming = Naming::Path;
            for (constrained, pattern) in &options.constraints {
                let constrained = if constrained == param { &nested_param } else { constrained };
                frame.constraints.push((constrained.clone(), pattern.clone()));
            }
            frame.resource = Some(info.clone());
            frame.outside = Some(outside);
            frame.shallow = shallow;
        };
        self.within(change, nested);
    }

    fn add_resource<C: Resource>(&mut self, name: &str, options: Options, nested: &mut dyn FnMut(&mut Router)) {
        let singular = options.name.clone().unwrap_or_else(|| name.replace('-', "_"));
        let frame = self.frame();
        let prefix = frame.prefix.clone();
        let path = join_path(&frame.path, options.path.as_deref().unwrap_or(name));
        let info = ResourceInfo {
            controller: ControllerInfo::of::<C>(),
            member_path: path.clone(),
            member_name: format!("{prefix}{singular}"),
            collection_path: path.clone(),
            collection_name: format!("{prefix}{}", pluralize(&singular)),
        };
        let actions: [(&str, &str, Handler); 7] = [
            ("new", "GET", handler(C::new)),
            ("edit", "GET", handler(C::edit)),
            ("show", "GET", handler(C::show)),
            ("update", "PATCH", handler(C::update)),
            ("update", "PUT", handler(C::update)),
            ("destroy", "DELETE", handler(C::destroy)),
            ("create", "POST", handler(C::create)),
        ];
        let change = |frame: &mut Frame| {
            frame.path = String::new();
            frame.add_controller(info.controller.clone());
        };
        self.within(change, |r| {
            for (action, method, handler) in actions.into_iter().filter(|(action, ..)| options.includes(action)) {
                let (path, name) = match action {
                    "new" | "edit" => (format!("{path}/{action}"), format!("{action}_{}", info.member_name)),
                    _ => (path.clone(), info.member_name.clone()),
                };
                r.add_action(method, &path, handler, action, name);
            }
        });
        let change = |frame: &mut Frame| {
            let outside = (frame.path.clone(), prefix.clone());
            frame.path = path.clone();
            frame.prefix = format!("{prefix}{singular}_");
            frame.naming = Naming::Path;
            frame.resource = Some(info.clone());
            frame.outside.get_or_insert(outside);
        };
        self.within(change, nested);
    }

    /// Several actions share a path, and the first of them gets the name.
    fn add_action(&mut self, method: &str, path: &str, handler: Handler, action: &str, name: String) {
        self.within(
            |frame| frame.naming = Naming::Nothing,
            |r| {
                r.add(method, path, handler, ("", action), Some(name));
            },
        );
    }

    /// Routes acting on one member: `/posts/:id/publish` named `publish_post`.
    pub fn member(&mut self, draw: impl FnOnce(&mut Router)) {
        self.within_resource("member", |info| (info.member_path, info.member_name), draw);
    }

    /// Routes acting on the collection: `/posts/search` named `search_posts`.
    pub fn collection(&mut self, draw: impl FnOnce(&mut Router)) {
        self.within_resource("collection", |info| (info.collection_path, info.collection_name), draw);
    }

    fn within_resource(&mut self, method: &str, place: impl FnOnce(ResourceInfo) -> (String, String), draw: impl FnOnce(&mut Router)) {
        let Some(info) = self.frame().resource.clone() else {
            self.errors.push(format!("`{method}` is only possible inside of a resource: `r.resources::<..>(..).nested(..)`"));
            return;
        };
        let controller = info.controller.clone();
        let (path, name) = place(info);
        let change = |frame: &mut Frame| {
            frame.path = path;
            frame.naming = Naming::Before(name);
            frame.add_controller(controller);
        };
        self.within(change, draw);
    }
}
