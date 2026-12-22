//! RESTful routes: `resources`, `resource`, `member` and `collection`.

use super::pattern::unanchored;
use super::router::{ControllerInfo, Frame, Naming, Router, join_path};
use super::{Handler, handler};
use crate::controller::Resource;
use crate::support::{pluralize, singularize};

/// Options for `resources` / `resource`.
#[derive(Debug, Clone, Default)]
pub struct ResourceOptions {
    only: Option<Vec<String>>,
    except: Vec<String>,
    path: Option<String>,
    param: Option<String>,
    name: Option<String>,
    singular: Option<String>,
    constraints: Vec<(String, String)>,
    shallow: bool,
}

impl ResourceOptions {
    /// `only: [:index, :show]`
    pub fn only(mut self, actions: &[&str]) -> Self {
        self.only = Some(actions.iter().map(|s| s.to_string()).collect());
        self
    }

    /// `except: [:destroy]`
    pub fn except(mut self, actions: &[&str]) -> Self {
        self.except = actions.iter().map(|s| s.to_string()).collect();
        self
    }

    /// `path: "articles"` – URL segment differs from the resource name.
    pub fn path(mut self, path: &str) -> Self {
        self.path = Some(path.to_string());
        self
    }

    /// `param: :slug` – name of the identifier segment (default `id`).
    pub fn param(mut self, param: &str) -> Self {
        self.param = Some(param.to_string());
        self
    }

    /// `as: "articles"` – the helpers have another name than the resource.
    pub fn name(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    /// The singular of the name, where English rules don't give it: `yazi` for `yazilar`.
    pub fn singular(mut self, singular: &str) -> Self {
        self.singular = Some(singular.to_string());
        self
    }

    /// `constraints: { id: /\d+/ }`
    pub fn constraint(mut self, param: &str, pattern: &str) -> Self {
        self.constraints.push((param.to_string(), unanchored(pattern).to_string()));
        self
    }

    /// `shallow: true` – leave the parent out of the paths that a member's own id is enough for:
    /// `/posts/:post_id/comments`, but `/comments/:id`. Also applies to the resources inside.
    pub fn shallow(mut self) -> Self {
        self.shallow = true;
        self
    }

    fn includes(&self, action: &str) -> bool {
        self.only.as_ref().is_none_or(|only| only.iter().any(|a| a == action)) && !self.except.iter().any(|a| a == action)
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
    /// The seven RESTful routes for a resource.
    pub fn resources<C: Resource>(&mut self, name: &str) {
        self.resources_with::<C>(name, ResourceOptions::default(), |_| {});
    }

    /// `resources` with options and nested routes.
    pub fn resources_with<C: Resource>(&mut self, name: &str, options: ResourceOptions, nested: impl FnOnce(&mut Router)) {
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

    /// A singular resource (`resource :profile`): no index, no `:id`.
    pub fn resource<C: Resource>(&mut self, name: &str) {
        self.resource_with::<C>(name, ResourceOptions::default(), |_| {});
    }

    pub fn resource_with<C: Resource>(&mut self, name: &str, options: ResourceOptions, nested: impl FnOnce(&mut Router)) {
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
            self.errors.push(format!("`{method}` is only possible inside of `resources_with` or `resource_with`"));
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
